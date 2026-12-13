//! Writable Linux AppImage verification helpers: writability probe, fast ELF64 + SquashFS `hsqs`
//! binary pre-validation, FUSE-first `--version` + `OPENCODE_STAGE_WARM=1` verification and
//! cache warming with `noexec`-safe private `extract-tmp` fallback, bounded non-blocking
//! `FD_CLOEXEC` pipe drain, `sync_file_range` writeback, and mode sanitization.

#![allow(unsafe_code)]

use std::ffi::OsStr;
use std::fs::{self, DirBuilder, File, OpenOptions, Permissions};
use std::io::{self, Read as _, Seek as _, SeekFrom};
use std::os::fd::{AsRawFd as _, RawFd};
use std::os::unix::fs::{DirBuilderExt as _, FileTypeExt as _, MetadataExt as _, PermissionsExt as _};
use std::os::unix::process::CommandExt as _;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use super::dirfd::{self, VerifiedDir};
use super::env;

static PROBE_SEQ: AtomicU64 = AtomicU64::new(1);

const FUSE_VERIFY_TIMEOUT: Duration = Duration::from_secs(10);
const EXTRACT_VERIFY_TIMEOUT: Duration = Duration::from_secs(30);
const POST_EXIT_DRAIN_WINDOW: Duration = Duration::from_millis(50);
const PGID_WAIT_BUDGET: Duration = Duration::from_millis(500);
const MAX_VERIFY_OUTPUT: usize = 64 * 1024;

/// Strips setuid/setgid/sticky and group/world write bits, preserving safe read/exec bits with
/// owner `rwx` (`0700..=0755`).
pub fn sanitize_exec_mode(orig_mode: u32) -> u32 {
    (orig_mode & 0o755) | 0o700
}

/// Asynchronous writeback hint (`sync_file_range(SYNC_FILE_RANGE_WRITE)`) used every 4 MiB
/// during streaming downloads so dirty page cache stays bounded and final `fdatasync` is fast.
pub fn sync_file_range_write(file: &File, offset: u64, len: u64) {
    if len == 0 {
        return;
    }
    // SAFETY: `file.as_raw_fd()` is a valid open descriptor and `SYNC_FILE_RANGE_WRITE` is a
    // non-blocking kernel writeback hint that does not alter ownership or memory safety.
    unsafe {
        let _ = libc::sync_file_range(
            file.as_raw_fd(),
            offset as libc::off64_t,
            len as libc::off64_t,
            libc::SYNC_FILE_RANGE_WRITE,
        );
    }
}

/// Verifies that `path` is a regular (non-symlink) AppImage in a verified parent directory owned
/// by this process's effective user, probes writability through a pinned `dirfd`, and returns the
/// verified parent directory's `(dev, ino)`.
pub fn check_writable(path: &Path) -> Result<(u64, u64), String> {
    let Some(parent) = path.parent().filter(|p| !p.as_os_str().is_empty()) else {
        return Err("AppImage has no parent directory".into());
    };
    let file_name = path
        .file_name()
        .ok_or_else(|| "AppImage has no file name".to_owned())?;
    let dest_name = dirfd::entry_name_cstring(file_name, "AppImage file name")?;
    let uid = dirfd::effective_uid();
    let parent_id = dirfd::check_parent_dir(parent, uid)?;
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
    let seq = PROBE_SEQ.fetch_add(1, Ordering::Relaxed);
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

/// Validates 64-bit little-endian ELF magic and host `e_machine` (`EM_X86_64` / `EM_AARCH64`),
/// returning the open file, total length, and 64-byte ELF header.
pub(super) fn validate_elf64_host_header(
    path: &Path,
    label: &str,
) -> Result<(File, u64, [u8; 64]), String> {
    let mut f = File::open(path)
        .map_err(|e| format!("could not open {label} for header check: {e}"))?;
    let file_len = f
        .metadata()
        .map_err(|e| format!("could not stat {label}: {e}"))?
        .len();
    if file_len < 64 {
        return Err(format!("{label} is too small to be an ELF64 executable"));
    }
    let mut ehdr = [0u8; 64];
    f.read_exact(&mut ehdr)
        .map_err(|e| format!("could not read {label} ELF64 header: {e}"))?;
    if &ehdr[0..4] != b"\x7fELF" {
        return Err(format!("{label} is missing ELF magic"));
    }
    if ehdr[4] != 2 || ehdr[5] != 1 {
        return Err(format!("{label} is not a 64-bit little-endian ELF"));
    }
    let e_machine = u16::from_le_bytes([ehdr[18], ehdr[19]]);
    let expected_machine: u16 = if cfg!(target_arch = "x86_64") {
        62 // EM_X86_64
    } else if cfg!(target_arch = "aarch64") {
        183 // EM_AARCH64
    } else {
        e_machine
    };
    if e_machine != expected_machine {
        return Err(format!(
            "{label} ELF machine {e_machine} does not match host {expected_machine}"
        ));
    }
    Ok((f, file_len, ehdr))
}

/// Validates outer ELF64 magic, little-endian host `e_machine`, and SquashFS `hsqs` magic at the
/// end of the Type-2 AppImage ELF runtime before executing anything.
pub fn validate_appimage_header(path: &Path) -> Result<(), String> {
    let (mut f, file_len, ehdr) = validate_elf64_host_header(path, "staged AppImage")?;
    if file_len < 68 {
        return Err("staged AppImage is too small to be an ELF64 Type-2 AppImage".into());
    }
    let read_u64 = |b: &[u8]| u64::from_le_bytes([b[0], b[1], b[2], b[3], b[4], b[5], b[6], b[7]]);
    let e_phoff = read_u64(&ehdr[32..40]);
    let e_shoff = read_u64(&ehdr[40..48]);
    let e_phentsize = u64::from(u16::from_le_bytes([ehdr[54], ehdr[55]]));
    let e_phnum = u64::from(u16::from_le_bytes([ehdr[56], ehdr[57]]));
    let e_shentsize = u64::from(u16::from_le_bytes([ehdr[58], ehdr[59]]));
    let e_shnum = u64::from(u16::from_le_bytes([ehdr[60], ehdr[61]]));

    let sh_end = if e_shoff > 0 && e_shnum > 0 {
        e_shoff.saturating_add(e_shnum.saturating_mul(e_shentsize))
    } else {
        0
    };
    let ph_end = if e_phoff > 0 && e_phnum > 0 {
        e_phoff.saturating_add(e_phnum.saturating_mul(e_phentsize))
    } else {
        0
    };
    let mut max_end = sh_end.max(ph_end).max(64);
    if e_shoff > 0 && e_shnum > 0 && e_shentsize >= 64 && e_shnum <= 512 && sh_end <= file_len {
        let mut sh = [0u8; 64];
        for i in 0..e_shnum {
            let off = e_shoff + i * e_shentsize;
            if f.seek(SeekFrom::Start(off)).is_ok() && f.read_exact(&mut sh).is_ok() {
                let sh_type = u32::from_le_bytes([sh[4], sh[5], sh[6], sh[7]]);
                if sh_type != 8 {
                    let sh_offset = read_u64(&sh[24..32]);
                    let sh_size = read_u64(&sh[32..40]);
                    max_end = max_end.max(sh_offset.saturating_add(sh_size));
                }
            }
        }
    }

    let check_hsqs = |f: &mut File, off: u64| -> bool {
        if off < 64 || off.saturating_add(4) > file_len {
            return false;
        }
        let mut magic = [0u8; 4];
        f.seek(SeekFrom::Start(off)).is_ok() && f.read_exact(&mut magic).is_ok() && &magic == b"hsqs"
    };
    if check_hsqs(&mut f, sh_end) || check_hsqs(&mut f, max_end) {
        return Ok(());
    }
    Err("staged AppImage is missing SquashFS (hsqs) payload after ELF runtime".into())
}

/// Returns `true` when `/dev/fuse` is a real FUSE character device (`major 10, minor 229`)
/// accessible for read/write (returns `false` when masked with `/dev/null`, `chmod 000`, or absent).
pub fn has_usable_fuse() -> bool {
    let Ok(f) = OpenOptions::new().read(true).write(true).open("/dev/fuse") else {
        return false;
    };
    let Ok(meta) = f.metadata() else { return false };
    if !meta.file_type().is_char_device() {
        return false;
    }
    let rdev = meta.rdev();
    libc::major(rdev) == 10 && libc::minor(rdev) == 229
}

pub(super) struct RemoveDirGuard(pub(super) PathBuf);

impl Drop for RemoveDirGuard {
    fn drop(&mut self) {
        fs::remove_dir_all(&self.0).ok();
    }
}

enum VerifyOutcome {
    Matched,
    VersionMismatch(String),
    ExecFailed(String),
}

fn set_cloexec_nonblock(fd: RawFd) -> io::Result<()> {
    // SAFETY: `fd` is an open pipe read end owned by `run_version_probe`. Setting `FD_CLOEXEC`
    // guarantees no grandchild inherits capture pipes and `O_NONBLOCK` keeps drains bounded.
    unsafe {
        if libc::fcntl(fd, libc::F_SETFD, libc::FD_CLOEXEC) < 0 {
            return Err(io::Error::last_os_error());
        }
        let flags = libc::fcntl(fd, libc::F_GETFL);
        if flags < 0 {
            return Err(io::Error::last_os_error());
        }
        if libc::fcntl(fd, libc::F_SETFL, flags | libc::O_NONBLOCK) < 0 {
            return Err(io::Error::last_os_error());
        }
    }
    Ok(())
}

/// Drains `fd` non-blockingly into `out` up to `MAX_VERIFY_OUTPUT` bytes while respecting
/// `deadline` on every read iteration (bounding both memory and wall-clock time). Returns `true`
/// on EOF or fatal error.
fn drain_pipe_bounded(fd: RawFd, out: &mut Vec<u8>, deadline: rune::time::Instant) -> bool {
    let mut buf = [0u8; 4096];
    loop {
        if rune::time::Instant::now() >= deadline {
            return false;
        }
        // SAFETY: `fd` is an open non-blocking pipe read descriptor.
        let n = unsafe { libc::read(fd, buf.as_mut_ptr().cast(), buf.len()) };
        if n > 0 {
            let take = (n as usize).min(MAX_VERIFY_OUTPUT.saturating_sub(out.len()));
            out.extend_from_slice(&buf[..take]);
            continue;
        }
        if n == 0 {
            return true;
        }
        match io::Error::last_os_error().raw_os_error() {
            Some(libc::EINTR) => continue,
            Some(libc::EAGAIN) => return false,
            _ => return true,
        }
    }
}

fn pgid_gone(pgid: libc::pid_t) -> bool {
    if pgid <= 0 {
        return true;
    }
    // SAFETY: `kill(-pgid, 0)` only probes whether any member of the process group still exists.
    let rc = unsafe { libc::kill(-pgid, 0) };
    rc != 0 && io::Error::last_os_error().raw_os_error() == Some(libc::ESRCH)
}

/// Forcefully terminates the child's entire process group (`-pgid`) and waits (strictly bounded)
/// for both leader `try_wait` reap and `kill(-pgid, 0) == ESRCH` so a stuck process can never
/// block verification or race `extract-tmp` cleanup.
fn kill_and_drain_pgrp(child: &mut Child, pgid: libc::pid_t) {
    if pgid > 0 {
        // SAFETY: `child` was spawned with `.process_group(0)`, so `-pgid` is its isolated pgrp.
        unsafe { libc::kill(-pgid, libc::SIGKILL) };
    }
    let deadline = rune::time::Instant::now() + PGID_WAIT_BUDGET;
    let mut leader_reaped = child.try_wait().ok().flatten().is_some();
    while (!leader_reaped || !pgid_gone(pgid)) && rune::time::Instant::now() < deadline {
        if !leader_reaped && child.try_wait().ok().flatten().is_some() {
            leader_reaped = true;
        }
        if leader_reaped && pgid_gone(pgid) {
            break;
        }
        std::thread::sleep(Duration::from_millis(5));
    }
}

/// Best-effort bounded warm-up for an optional bundled companion binary (such as unpacked
/// `share/<slug>/opencode-cli --version`). Runs with scrubbed display/AppImage env, null stdio,
/// isolated process group, and hard deadline; never propagates errors.
pub(super) fn warm_optional_binary(bin: &Path, cwd: &Path, timeout: Duration) {
    let old_appdir = std::env::var_os("APPDIR").map(PathBuf::from);
    let mut cmd = Command::new(bin);
    cmd.arg("--version")
        .current_dir(cwd)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .process_group(0);
    env::apply_scrubbed_env(&mut cmd, old_appdir.as_deref());
    cmd.env_remove("DISPLAY").env_remove("WAYLAND_DISPLAY");
    let Ok(mut child) = cmd.spawn() else {
        return;
    };
    let pgid = child.id() as libc::pid_t;
    let deadline = rune::time::Instant::now() + timeout;
    loop {
        match child.try_wait() {
            Ok(Some(_)) => {
                if !pgid_gone(pgid) {
                    kill_and_drain_pgrp(&mut child, pgid);
                }
                return;
            }
            Ok(None) if rune::time::Instant::now() >= deadline => {
                kill_and_drain_pgrp(&mut child, pgid);
                return;
            }
            Ok(None) => std::thread::sleep(Duration::from_millis(10)),
            Err(_) => {
                kill_and_drain_pgrp(&mut child, pgid);
                return;
            }
        }
    }
}

#[derive(Clone, Copy)]
struct VersionSpec<'a> {
    version: &'a str,
    channel: &'a str,
    allow_any_channel: bool,
}

fn run_version_probe(
    staged: &Path,
    stage_dir: &Path,
    spec: VersionSpec<'_>,
    extract_tmp: Option<&Path>,
    timeout: Duration,
) -> VerifyOutcome {
    let old_appdir = std::env::var_os("APPDIR").map(PathBuf::from);
    let mut cmd = Command::new(staged);
    cmd.arg("--version")
        .current_dir(stage_dir)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .process_group(0);
    env::apply_scrubbed_env(&mut cmd, old_appdir.as_deref());
    // Opt into single-launch Linux cache warming via `OPENCODE_STAGE_WARM=1` paired with
    // `--version` (rollback-safe: older binaries ignore the env var and still exit 0 cleanly on
    // `--version`), while stripping display vars so probes never touch X11/Wayland.
    cmd.env("OPENCODE_STAGE_WARM", "1")
        .env_remove("DISPLAY")
        .env_remove("WAYLAND_DISPLAY");
    if let Some(tmp) = extract_tmp {
        cmd.env("APPIMAGE_EXTRACT_AND_RUN", "1");
        cmd.env("TMPDIR", tmp);
    } else {
        cmd.env_remove("APPIMAGE_EXTRACT_AND_RUN");
    }

    let mut child = match cmd.spawn() {
        Ok(c) => c,
        Err(e) => return VerifyOutcome::ExecFailed(format!("could not run staged binary --version: {e}")),
    };
    let pgid = child.id() as libc::pid_t;
    let mut stdout_pipe = child.stdout.take();
    let mut stderr_pipe = child.stderr.take();
    if let Some(ref f) = stdout_pipe
        && let Err(e) = set_cloexec_nonblock(f.as_raw_fd())
    {
        kill_and_drain_pgrp(&mut child, pgid);
        return VerifyOutcome::ExecFailed(format!("could not configure stdout pipe: {e}"));
    }
    if let Some(ref f) = stderr_pipe
        && let Err(e) = set_cloexec_nonblock(f.as_raw_fd())
    {
        kill_and_drain_pgrp(&mut child, pgid);
        return VerifyOutcome::ExecFailed(format!("could not configure stderr pipe: {e}"));
    }

    let mut stdout_buf = Vec::new();
    let mut stderr_buf = Vec::new();
    let deadline = rune::time::Instant::now() + timeout;
    let mut exit_status = None;
    let mut post_exit_deadline: Option<rune::time::Instant> = None;

    loop {
        let drain_deadline = post_exit_deadline.map_or(deadline, |d| d.min(deadline));
        if let Some(ref f) = stdout_pipe
            && drain_pipe_bounded(f.as_raw_fd(), &mut stdout_buf, drain_deadline)
        {
            stdout_pipe = None;
        }
        if let Some(ref f) = stderr_pipe
            && drain_pipe_bounded(f.as_raw_fd(), &mut stderr_buf, drain_deadline)
        {
            stderr_pipe = None;
        }

        if exit_status.is_none() {
            match child.try_wait() {
                Ok(Some(status)) => {
                    exit_status = Some(status);
                    post_exit_deadline = Some(rune::time::Instant::now() + POST_EXIT_DRAIN_WINDOW);
                }
                Ok(None) => {}
                Err(e) => {
                    kill_and_drain_pgrp(&mut child, pgid);
                    return VerifyOutcome::ExecFailed(format!(
                        "failed waiting on staged binary --version: {e}"
                    ));
                }
            }
        }

        let now = rune::time::Instant::now();
        if let Some(status) = exit_status {
            let pipes_done = stdout_pipe.is_none() && stderr_pipe.is_none();
            let drain_expired = post_exit_deadline.is_some_and(|d| now >= d);
            if pipes_done || drain_expired || now >= deadline {
                if !pgid_gone(pgid) {
                    kill_and_drain_pgrp(&mut child, pgid);
                }
                if !status.success() {
                    let err_raw = String::from_utf8_lossy(&stderr_buf);
                    let detail = err_raw.trim();
                    let msg = if detail.is_empty() {
                        format!("staged binary --version exited with {status}")
                    } else {
                        format!("staged binary --version exited with {status}: {detail}")
                    };
                    return VerifyOutcome::ExecFailed(msg);
                }
                let raw = String::from_utf8_lossy(&stdout_buf);
                let reported = raw.trim();
                let expected = format!("opencode-rune {} ({})", spec.version, spec.channel);
                let matches = if spec.allow_any_channel {
                    reported == expected
                        || reported.starts_with(&format!("opencode-rune {} (", spec.version))
                } else {
                    reported == expected
                };
                if !matches {
                    return VerifyOutcome::VersionMismatch(format!(
                        "staged binary reported '{reported}', expected '{expected}'"
                    ));
                }
                return VerifyOutcome::Matched;
            }
        } else if now >= deadline {
            kill_and_drain_pgrp(&mut child, pgid);
            return VerifyOutcome::ExecFailed("staged binary --version timed out".into());
        }

        let cap_deadline = post_exit_deadline.map_or(deadline, |d| d.min(deadline));
        let rem_ms = cap_deadline.saturating_duration_since(now).as_millis().clamp(1, 10) as libc::c_int;
        let mut pfds = [
            libc::pollfd {
                fd: stdout_pipe.as_ref().map_or(-1, |f| f.as_raw_fd()),
                events: libc::POLLIN,
                revents: 0,
            },
            libc::pollfd {
                fd: stderr_pipe.as_ref().map_or(-1, |f| f.as_raw_fd()),
                events: libc::POLLIN,
                revents: 0,
            },
        ];
        // SAFETY: `pfds` is a valid 2-element `pollfd` array.
        let _ = unsafe { libc::poll(pfds.as_mut_ptr(), 2, rem_ms) };
    }
}

/// Verifies and warms an unpacked native ELF binary via `--version` with `OPENCODE_STAGE_WARM=1`
/// under a scrubbed environment, isolated process group, strictly bounded non-blocking `FD_CLOEXEC`
/// pipe drain, and hard timeout.
pub(super) fn probe_binary_version(
    staged_bin: &Path,
    cwd: &Path,
    expected_version: &str,
    expected_channel: &str,
    allow_any_channel: bool,
) -> Result<(), String> {
    validate_elf64_host_header(staged_bin, "staged binary")?;
    let spec = VersionSpec { version: expected_version, channel: expected_channel, allow_any_channel };
    match run_version_probe(staged_bin, cwd, spec, None, FUSE_VERIFY_TIMEOUT) {
        VerifyOutcome::Matched => Ok(()),
        VerifyOutcome::VersionMismatch(err) | VerifyOutcome::ExecFailed(err) => Err(err),
    }
}

/// Validates the staged AppImage binary header (`ELF64` + host arch + SquashFS `hsqs`), then
/// verifies and warms caches via FUSE natively (`--version` + `OPENCODE_STAGE_WARM=1`, 1 FUSE
/// mount, `0 B` extracted) when `/dev/fuse` is usable. Falls back to `APPIMAGE_EXTRACT_AND_RUN=1`
/// inside a private `0700` `stage_dir/extract-tmp` (cleaned up unconditionally via RAII drop
/// guard, even on timeout/error) only when FUSE is unavailable or fails, returning
/// `Ok(needs_extract_and_run)`.
pub fn verify_version(
    staged: &Path,
    stage_dir: &Path,
    expected_version: &str,
    expected_channel: &str,
    allow_any_channel: bool,
) -> Result<bool, String> {
    validate_appimage_header(staged)?;
    let spec = VersionSpec { version: expected_version, channel: expected_channel, allow_any_channel };

    if has_usable_fuse() && !env::launched_extracted() {
        match run_version_probe(staged, stage_dir, spec, None, FUSE_VERIFY_TIMEOUT) {
            VerifyOutcome::Matched => return Ok(false),
            VerifyOutcome::VersionMismatch(err) => return Err(err),
            VerifyOutcome::ExecFailed(why) => {
                eprintln!("updater: FUSE --version check failed ({why}); retrying with extract-and-run");
            }
        }
    }

    let extract_tmp = stage_dir.join("extract-tmp");
    let mut b = DirBuilder::new();
    b.mode(0o700);
    if fs::symlink_metadata(&extract_tmp).is_err() {
        b.create(&extract_tmp)
            .map_err(|e| format!("could not create private extract-tmp: {e}"))?;
    }
    fs::set_permissions(&extract_tmp, Permissions::from_mode(0o700))
        .map_err(|e| format!("could not secure extract-tmp: {e}"))?;
    let _cleanup = RemoveDirGuard(extract_tmp.clone());

    match run_version_probe(staged, stage_dir, spec, Some(&extract_tmp), EXTRACT_VERIFY_TIMEOUT) {
        VerifyOutcome::Matched => Ok(true),
        VerifyOutcome::VersionMismatch(err) | VerifyOutcome::ExecFailed(err) => Err(err),
    }
}