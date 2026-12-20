//! Sidecar engine process launch, socket path preparation, fault classification, and OS teardown.

use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, ExitStatus, Stdio};
#[cfg(windows)]
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{MutexGuard, PoisonError, mpsc};
use std::time::Duration;

use rune::time::Instant;

use super::{Link, UnixStream, WireResult, is_sock_preserved, lost, os_proc, wire_stream};
use crate::engine_log;
use crate::installer::{self, Ended, EngineStatus, Fault, Installed};
use crate::machine::{ConnectOrigin, EngineEvent};
use crate::profile;

/// How long a new engine may take to open its socket: the first start after an install can take
/// several seconds while the OS scans the freshly unpacked files (Windows Defender does, for
/// each new DLL).
const LISTEN_TIMEOUT: Duration = Duration::from_secs(60);

#[cfg(windows)]
static SPAWN_SOCK_SEQ: AtomicU64 = AtomicU64::new(1);

/// Waits on Windows `CpuFirst` async DX12 handover before spawning the sidecar so hybrid
/// iGPU + dGPU systems never launch with `adapter_luid == None` onto DXGI Adapter 0.
#[cfg(windows)]
fn wait_win_launch_target(
    initial_software: bool,
    is_current: impl Fn() -> bool,
) -> Option<(bool, Option<(i32, u32)>)> {
    use crate::client::{WinStartupTier, win_startup_tier_gate};
    const HANDOVER_TIMEOUT: Duration = Duration::from_secs(10);
    const INITIAL_POLL_SLICE: Duration = Duration::from_millis(16);
    const MAX_POLL_SLICE: Duration = Duration::from_millis(250);

    if initial_software {
        return Some((true, None));
    }
    if let Some(luid) = rune::native_surface::windows::adapter_luid() {
        return Some((false, Some(luid)));
    }
    let started = Instant::now();
    let mut poll_slice = INITIAL_POLL_SLICE;
    let (lock, cvar) = win_startup_tier_gate();
    let mut state = lock.lock().unwrap_or_else(PoisonError::into_inner);
    loop {
        if !is_current() {
            return None;
        }
        if let Some(luid) = rune::native_surface::windows::adapter_luid() {
            return Some((false, Some(luid)));
        }
        match *state {
            WinStartupTier::Software => return Some((true, None)),
            WinStartupTier::HardwareGpu => {
                let luid = rune::native_surface::windows::adapter_luid();
                return Some((luid.is_none(), luid));
            }
            WinStartupTier::Untracked | WinStartupTier::AwaitingHandover => {
                let remaining = HANDOVER_TIMEOUT.saturating_sub(started.elapsed());
                if remaining.is_zero() {
                    let luid = rune::native_surface::windows::adapter_luid();
                    // Never spawn accelerated D3D11 mode without a settled DX12 adapter LUID.
                    return Some((luid.is_none(), luid));
                }
                // Rune updates `adapter_luid()` without notifying this gate, and continuous input
                // can pause handover before `note_render_tier` fires; back off 16 -> 250 ms while
                // keeping condvar wakeups for cancellations and render-tier updates.
                let (next, wait) = cvar
                    .wait_timeout(state, remaining.min(poll_slice))
                    .unwrap_or_else(PoisonError::into_inner);
                state = next;
                if wait.timed_out() {
                    poll_slice = (poll_slice * 2).min(MAX_POLL_SLICE);
                }
            }
        }
    }
}

/// The engine at `bin`, serving `sock` and keeping its sign-ins in `profile`, in the app's
/// language. On settled software tiers (`software_frames == true`), passes `--cpu-frames` and
/// omits GPU adapter / dmabuf render-node hints so the sidecar launches directly in supported
/// software OSR mode. On hardware GPUs, preserves shared-texture adapter/node negotiation.
fn engine_command(
    bin: &Path,
    sock: &Path,
    profile: &Path,
    extension_args: &[String],
    software_frames: bool,
    #[cfg(windows)] adapter_luid: Option<(i32, u32)>,
) -> Command {
    let mut cmd = Command::new(bin);
    cmd.arg("--socket")
        .arg(sock)
        .arg("--lang")
        .arg(chromium_locale(opencode_i18n::locale().id()))
        .env(profile::PROFILE_ENV, profile);
    // Redirect Unix `TMPDIR` before `exec` so libSystem, Foundation, AppKit, and Chromium's
    // `ProcessSingleton` never touch macOS `/var/folders` even before `main()` runs.
    #[cfg(unix)]
    if let Some(temp) = prepare_unix_tmpdir_for_spawn(profile) {
        cmd.env("TMPDIR", &temp).env("TMP", &temp).env("TEMP", &temp);
    }
    for spec in extension_args {
        cmd.arg("--extension").arg(spec);
    }
    if software_frames {
        cmd.arg("--cpu-frames");
    }
    // Pipe stderr to a bounded host drain thread (or inherit when tracing) so panics, bind errors,
    // and Chromium fatal messages are preserved without leaking a writable file handle to children.
    cmd.stdin(Stdio::null()).stdout(Stdio::piped()).stderr(engine_log::stderr_stdio());
    // Put the engine in its own process group (`pgid == pid`) so hung-engine teardown can kill
    // the entire CEF process tree (browser + renderer + GPU + utility subprocesses) with `-pgid`.
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        cmd.process_group(0);
    }
    #[cfg(any(windows, target_os = "linux"))]
    if !software_frames {
        #[cfg(windows)]
        if let Some((high, low)) = adapter_luid {
            cmd.arg("--adapter-luid").arg(format!("{high},{low}"));
        }
        #[cfg(target_os = "linux")]
        if let Some(node) = crate::dmabuf::device() {
            cmd.arg("--dmabuf-device").arg(node);
        }
    }
    cmd
}

/// Maximum Unix `TMPDIR` length leaving safe headroom inside `sockaddr_un.sun_path` for
/// Chromium's `ProcessSingleton` temp directory and `SingletonSocket` (matches
/// `apps/browser-engine/src/startup/temp.rs`).
#[cfg(target_os = "macos")]
const MAX_UNIX_TMPDIR_BYTES: usize = 36;
#[cfg(all(unix, not(target_os = "macos")))]
const MAX_UNIX_TMPDIR_BYTES: usize = 48;

#[cfg(unix)]
const UNIX_TEMP_PREFIX: &str = "oc-";

#[cfg(unix)]
fn is_valid_unix_tmpdir(path: &Path) -> bool {
    path.as_os_str().len() <= MAX_UNIX_TMPDIR_BYTES && !path.to_string_lossy().contains(',')
}

#[cfg(unix)]
fn canonical_profile_path(profile: &Path) -> PathBuf {
    if let Ok(c) = std::fs::canonicalize(profile) {
        return c;
    }
    if let (Some(parent), Some(name)) = (profile.parent(), profile.file_name())
        && let Ok(c_parent) = std::fs::canonicalize(parent)
    {
        return c_parent.join(name);
    }
    profile.to_path_buf()
}

/// Prepares the deterministic private `0700` Unix temp directory for `profile` before spawning
/// the engine (creating/verifying only — never deleting children, because a still-exiting engine
/// may hold `profile/engine.lock` until the new sidecar acquires it).
#[cfg(unix)]
#[allow(unsafe_code)]
fn prepare_unix_tmpdir_for_spawn(profile: &Path) -> Option<PathBuf> {
    use std::os::unix::fs::DirBuilderExt as _;

    let in_profile = profile.join("Temp");
    if is_valid_unix_tmpdir(&in_profile)
        && std::fs::DirBuilder::new().recursive(true).mode(0o700).create(profile).is_ok()
        && ensure_private_unix_dir(&in_profile)
    {
        return Some(in_profile);
    }
    // SAFETY: `geteuid` takes no pointers and returns this process's effective UID.
    let uid = unsafe { libc::geteuid() };
    let tag = unix_profile_tag(profile);
    let candidate = PathBuf::from(format!("/tmp/{UNIX_TEMP_PREFIX}{uid}-{tag}"));
    (is_valid_unix_tmpdir(&candidate) && ensure_private_unix_dir(&candidate)).then_some(candidate)
}

/// Collision-resistant 64-bit (16 lowercase hex chars) hash of the canonical profile path.
#[cfg(unix)]
fn unix_profile_tag(profile: &Path) -> String {
    use rune_sha::Sha256;
    use std::os::unix::ffi::OsStrExt as _;
    let canonical = canonical_profile_path(profile);
    let digest = Sha256::digest(canonical.as_os_str().as_bytes());
    format!(
        "{:02x}{:02x}{:02x}{:02x}{:02x}{:02x}{:02x}{:02x}",
        digest[0], digest[1], digest[2], digest[3], digest[4], digest[5], digest[6], digest[7]
    )
}

#[cfg(unix)]
#[allow(unsafe_code)]
fn ensure_private_unix_dir(path: &Path) -> bool {
    use std::ffi::CString;
    use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
    use std::os::unix::ffi::OsStrExt as _;
    use std::os::unix::fs::DirBuilderExt as _;

    match std::fs::DirBuilder::new().mode(0o700).create(path) {
        Ok(()) => {}
        Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {}
        Err(_) => return false,
    }
    let Ok(c_path) = CString::new(path.as_os_str().as_bytes()) else {
        return false;
    };
    // SAFETY: `c_path` is a valid NUL-terminated path; `O_NOFOLLOW | O_DIRECTORY` refuses
    // symlinks and non-directories atomically in the kernel.
    let raw_fd = unsafe {
        libc::open(
            c_path.as_ptr(),
            libc::O_RDONLY | libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC,
        )
    };
    if raw_fd < 0 {
        return false;
    }
    // SAFETY: `raw_fd` is a newly opened descriptor owned exclusively by this scope.
    let fd = unsafe { OwnedFd::from_raw_fd(raw_fd) };
    let mut st = std::mem::MaybeUninit::<libc::stat>::uninit();
    // SAFETY: `fd` is a valid open directory descriptor and `st` is writable memory for `fstat`.
    if unsafe { libc::fstat(fd.as_raw_fd(), st.as_mut_ptr()) } != 0 {
        return false;
    }
    // SAFETY: `fstat` succeeded and initialized `st`.
    let st = unsafe { st.assume_init() };
    // SAFETY: `geteuid` takes no pointers and returns this process's effective UID.
    let uid = unsafe { libc::geteuid() };
    if st.st_uid != uid || (st.st_mode & libc::S_IFMT) != libc::S_IFDIR {
        return false;
    }
    if (st.st_mode & 0o7777) != 0o700 {
        // SAFETY: `fd` is an open directory owned by `uid`; `fchmod` avoids path-based TOCTOU.
        let rc = unsafe { libc::fchmod(fd.as_raw_fd(), 0o700) };
        if rc != 0 {
            return false;
        }
    }
    true
}

fn chromium_locale(id: &str) -> &str {
    match id {
        "en" => "en-US",
        "zh" => "zh-CN",
        "zht" => "zh-TW",
        "no" => "nb",
        other => other,
    }
}

#[cfg(not(windows))]
fn prepare_spawn_socket(base: &Path, _profile: &Path) -> PathBuf {
    std::fs::remove_file(base).ok();
    base.to_owned()
}

#[cfg(windows)]
fn prepare_spawn_socket(base: &Path, profile: &Path) -> PathBuf {
    std::fs::remove_file(base).ok();
    if matches!(std::fs::symlink_metadata(base), Err(e) if e.kind() == std::io::ErrorKind::NotFound) {
        return base.to_owned();
    }
    let Some(parent) = base.parent() else {
        return base.to_owned();
    };
    let stem = base.file_stem().and_then(|s| s.to_str()).unwrap_or("browser");
    let short_stem = match stem.rsplit_once('-') {
        Some((_, tag)) if !tag.is_empty() => format!("b-{tag}"),
        _ => stem.chars().take(10).collect(),
    };
    let (full_prefix, short_prefix) = (format!("{stem}-"), format!("{short_stem}-"));
    let is_numeric_sibling = |name: &str| {
        let Some(without_ext) = name.strip_suffix(".sock") else { return false };
        without_ext
            .strip_prefix(&full_prefix)
            .or_else(|| without_ext.strip_prefix(&short_prefix))
            .is_some_and(|digits| !digits.is_empty() && digits.bytes().all(|b| b.is_ascii_digit()))
    };
    if let Ok(entries) = std::fs::read_dir(parent) {
        for entry in entries.flatten() {
            if entry.file_name().to_str().is_some_and(is_numeric_sibling)
                && entry.file_type().is_ok_and(|ft| !ft.is_dir() && !ft.is_symlink())
                && entry.metadata().is_ok_and(|m| m.len() == 0)
            {
                std::fs::remove_file(entry.path()).ok();
            }
        }
    }
    const MAX_BYTES: usize = 107;
    for _ in 0..16 {
        let seq = SPAWN_SOCK_SEQ.fetch_add(1, Ordering::Relaxed);
        let mut candidate = parent.join(format!("{stem}-{seq}.sock"));
        if candidate.as_os_str().len() > MAX_BYTES {
            candidate = parent.join(format!("{short_stem}-{seq}.sock"));
        }
        if candidate.as_os_str().len() <= MAX_BYTES
            && matches!(std::fs::symlink_metadata(&candidate), Err(e) if e.kind() == std::io::ErrorKind::NotFound)
        {
            engine_log::log(
                Some(profile),
                &format!("socket busy ({}), using fallback {}", base.display(), candidate.display()),
            );
            return candidate;
        }
    }
    base.to_owned()
}

fn fail_spawn(link: &Link, engine: &Installed, fault: Fault) {
    if matches!(fault, Fault::Damaged(_)) {
        discard(engine);
    }
    link.set(EngineStatus::Failed(fault.into()));
}

/// Starts the engine and connects to it as soon as it listens (it says so on its output), on
/// the calling thread.
pub(crate) fn spawn_and_attach(
    engine: &Installed,
    sock: &Path,
    profile: &Path,
    mach_service: Option<String>,
    link: &Link,
    gate: &MutexGuard<'_, ()>,
) {
    if !link.current() || is_sock_preserved(sock, Some(profile)) {
        return;
    }
    #[cfg(windows)]
    let Some((resolved_software, win_adapter_luid)) =
        wait_win_launch_target(link.software_frames, || link.current())
    else {
        return;
    };
    profile::wait_until_free(profile, profile::UNLOCK_WAIT);
    if !link.current() || is_sock_preserved(sock, Some(profile)) {
        return;
    }
    let spawn_sock = prepare_spawn_socket(sock, profile);
    let mut link = link.clone();
    link.sock = spawn_sock.clone();
    #[cfg(windows)]
    {
        link.software_frames = resolved_software;
    }
    crate::prompts::scrub_chromium_preferences_for_older_engine(profile, &link.profile_permissions);
    #[cfg(windows)]
    if let Some(dir) = engine.bin.parent()
        && let Err(e) = crate::unpack::grant_sandbox_rx(dir)
    {
        let msg = format!("sandbox permissions: {e}");
        engine_log::log(Some(profile), &format!("gen={} launch-failed {msg}", link.generation));
        return link.set(EngineStatus::Failed(Fault::Launch(msg).into()));
    }
    let started = Instant::now();
    engine_log::log(
        Some(profile),
        &format!(
            "gen={} spawn bin={} sock={} software_frames={}",
            link.generation,
            engine.bin.display(),
            spawn_sock.display(),
            link.software_frames,
        ),
    );
    let mut cmd = engine_command(
        &engine.bin,
        &spawn_sock,
        profile,
        &link.extension_args,
        link.software_frames,
        #[cfg(windows)]
        win_adapter_luid,
    );
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        use windows::Win32::System::Threading::CREATE_SUSPENDED;
        // Start suspended so the child is assigned to its Job Object before it can execute or
        // spawn any CEF renderer/GPU/utility subprocesses.
        cmd.creation_flags(CREATE_SUSPENDED.0);
    }
    let mut child = match cmd.spawn() {
        Ok(child) => child,
        Err(e) => {
            let fault = spawn_fault(&e);
            engine_log::log(Some(profile), &format!("gen={} spawn-err fault={fault} os_err={e}", link.generation));
            return fail_spawn(&link, engine, fault);
        }
    };
    let group = match os_proc::ChildGroup::attach(&child) {
        Ok(group) => group,
        Err(err) => {
            engine_log::log(
                Some(profile),
                &format!("gen={} pid={} win-job-attach-failed: {err}", link.generation, child.id()),
            );
            // Terminate the CREATE_SUSPENDED child via TerminateProcess (`Child::kill`) and
            // reap it rather than resuming an un-jobbed orphan-prone engine process.
            child.kill().ok();
            reap_killed(child);
            std::fs::remove_file(&spawn_sock).ok();
            return link.set(EngineStatus::Failed(
                Fault::Launch(format!("could not attach engine process to job object: {err}")).into(),
            ));
        }
    };
    #[cfg(windows)]
    if !os_proc::resume_threads(child.id()) {
        engine_log::log(Some(profile), &format!("gen={} pid={} resume-failed", link.generation, child.id()));
        group.terminate_and_reap(child);
        std::fs::remove_file(&spawn_sock).ok();
        return link.set(EngineStatus::Failed(Fault::Launch("could not resume engine process".to_owned()).into()));
    }
    if let Some(stderr) = child.stderr.take() {
        link.stderr = Some(engine_log::capture_stderr(stderr, profile.to_path_buf()));
    }
    let Some(stdout) = child.stdout.take() else {
        group.terminate_and_reap(child);
        engine_log::log(Some(profile), &format!("gen={} missing stdout pipe", link.generation));
        return link.set(EngineStatus::Failed(Fault::Exited(None).into()));
    };
    let (said, heard) = mpsc::channel();
    if std::thread::Builder::new()
        .name("opencode-browser-listen".into())
        .spawn(move || {
            let mut line = String::new();
            said.send(BufReader::new(stdout).read_line(&mut line).is_ok_and(|n| n > 0) && line.trim() == "listening").ok();
        })
        .is_err()
    {
        group.terminate_and_reap(child);
        engine_log::log(Some(profile), &format!("gen={} listen-thread-spawn-failed", link.generation));
        return link.set(EngineStatus::Failed(Fault::Launch("no thread to start it on".to_owned()).into()));
    }
    match heard.recv_timeout(LISTEN_TIMEOUT) {
        Ok(true) => {
            engine_log::log(
                Some(profile),
                &format!("gen={} pid={} listening after {}ms", link.generation, child.id(), started.elapsed().as_millis()),
            );
        }
        Ok(false) => {
            let pid = child.id();
            let fault = exit_fault(child, group, engine);
            engine_log::log(
                Some(profile),
                &format!(
                    "gen={} pid={} exited-before-listen after {}ms fault={fault}{}",
                    link.generation,
                    pid,
                    started.elapsed().as_millis(),
                    link.stderr_suffix(),
                ),
            );
            std::fs::remove_file(&spawn_sock).ok();
            return fail_spawn(&link, engine, fault);
        }
        Err(_) => {
            engine_log::log(
                Some(profile),
                &format!(
                    "gen={} pid={} listen-timeout ({}s){}",
                    link.generation,
                    child.id(),
                    LISTEN_TIMEOUT.as_secs(),
                    link.stderr_suffix(),
                ),
            );
            group.terminate_and_reap(child);
            std::fs::remove_file(&spawn_sock).ok();
            return link.set(EngineStatus::Failed(Fault::Hung.into()));
        }
    }
    rune::marks::mark("browser.engine.listening");
    if !link.current() {
        reap_detached(child, group);
        return;
    }
    let pid = child.id();
    let sidecar = group.id();
    match UnixStream::connect(&spawn_sock) {
        Ok(stream) => match wire_stream(stream, mach_service, &link, ConnectOrigin::Spawned, Some(sidecar), Some(pid), gate) {
            WireResult::Attached => {}
            // Do not kill `child`: on `Stale` a newer generation may already be using it on the
            // same socket, and on `Failed` a newer generation may attach once `lost` released
            // `shared`. An unused engine exits on its own after `RECONNECT_GRACE`.
            WireResult::Stale | WireResult::Failed => {
                reap_detached(child, group);
                return;
            }
        },
        Err(e) => {
            engine_log::log(
                Some(profile),
                &format!("gen={} pid={} connect-failed sock={} err={e}", link.generation, pid, spawn_sock.display()),
            );
            if link.current() {
                group.terminate_and_reap(child);
                std::fs::remove_file(&spawn_sock).ok();
            } else {
                reap_detached(child, group);
            }
            let stderr = link.stderr.as_ref().and_then(engine_log::StderrTail::brief);
            return link.set(EngineStatus::Failed(Fault::Stopped { ended: None, stderr }.into()));
        }
    }
    let link_err = link.clone();
    if std::thread::Builder::new()
        .name("opencode-browser-watch".into())
        .spawn(move || {
            let mut group = group;
            let pre_ended = wait_until_exited(&child);
            // Invalidate `sidecar` in both the OS kill registry and `SharedEngine` BEFORE reaping
            // `child` so Retry/shutdown can never signal a recycled PID.
            group.unregister_before_reap();
            link.shared.lock().unwrap_or_else(PoisonError::into_inner).step(EngineEvent::ProcessExited {
                generation: link.generation,
                sidecar,
            });
            let ended = reap_child(&mut child, pre_ended);
            drop(child);
            group.finish();
            lost(&link, ended);
        })
        .is_err()
    {
        link_err.shared.lock().unwrap_or_else(PoisonError::into_inner).step(EngineEvent::ProcessExited {
            generation: link_err.generation,
            sidecar,
        });
    }
}

fn spawn_fault(err: &std::io::Error) -> Fault {
    #[cfg(windows)]
    match err.raw_os_error() {
        // ERROR_FILE_NOT_FOUND, ERROR_PATH_NOT_FOUND, ERROR_BAD_EXE_FORMAT, ERROR_EXE_MACHINE_TYPE_MISMATCH.
        Some(code @ (2 | 3 | 193 | 216)) => return Fault::Damaged(code as u32),
        // ERROR_ACCESS_DENIED, ERROR_VIRUS_INFECTED, ERROR_VIRUS_DELETED, policy / Smart App Control blocks.
        Some(5 | 225 | 226 | 786 | 1260 | 4551) => return Fault::Prevented(err.to_string()),
        _ => {}
    }
    #[cfg(unix)]
    if matches!(err.kind(), std::io::ErrorKind::NotFound) {
        return Fault::Damaged(err.raw_os_error().unwrap_or_default() as u32);
    }
    Fault::Launch(err.to_string())
}

/// Waits for a superseded child to exit on its own so its Windows Job Object handle stays open
/// while a newer generation may still use it, invalidating its PID before reaping it.
fn reap_detached(mut child: Child, mut group: os_proc::ChildGroup) {
    std::thread::Builder::new()
        .name("opencode-browser-reap".into())
        .spawn(move || {
            let _ = wait_until_exited(&child);
            group.unregister_before_reap();
            child.wait().ok();
            drop(child);
            group.finish();
        })
        .ok();
}

const REAP_WAIT: Duration = Duration::from_millis(500);

#[cfg(windows)]
#[allow(unsafe_code)]
fn wait_process_timeout(child: &Child, timeout: Duration) -> bool {
    use std::os::windows::io::AsRawHandle;
    use windows::Win32::Foundation::{HANDLE, WAIT_OBJECT_0};
    use windows::Win32::System::Threading::{INFINITE, WaitForSingleObject};
    let millis = u32::try_from(timeout.as_millis()).unwrap_or(INFINITE - 1).min(INFINITE - 1);
    // SAFETY: `child` owns a live process handle for the duration of this call.
    unsafe { WaitForSingleObject(HANDLE(child.as_raw_handle()), millis) == WAIT_OBJECT_0 }
}

#[cfg(unix)]
#[allow(unsafe_code)]
fn kill_unix_group(pid: u32, child: &mut Child) {
    if let Ok(raw) = libc::pid_t::try_from(pid) && raw > 1 {
        // SAFETY: `engine_command` isolates every sidecar in `pgid == pid`; `child` is held unreaped
        // under mutex so neither `pid` nor `pgid` can recycle, and `raw > 1` ensures `-raw <= -2`.
        unsafe { libc::kill(-raw, libc::SIGKILL); }
    }
    child.kill().ok();
}

/// Reaps a freshly killed child synchronously (bounded to 500 ms so uninterruptible kernel I/O
/// cannot stall the connect thread, falling back to a detached reaper so no zombie remains).
pub(super) fn reap_killed(mut child: Child) {
    if !matches!(child.try_wait(), Ok(None)) { return; }
    #[cfg(windows)]
    {
        if wait_process_timeout(&child, REAP_WAIT) { child.try_wait().ok(); return; }
        std::thread::Builder::new().name("opencode-browser-reap".into()).spawn(move || { child.wait().ok(); }).ok();
    }
    #[cfg(unix)]
    {
        let slot = std::sync::Arc::new(std::sync::Mutex::new(Some(child)));
        let reaper = slot.clone();
        let (tx, rx) = mpsc::channel();
        let spawned = std::thread::Builder::new().name("opencode-browser-reap".into()).spawn(move || {
            let taken = reaper.lock().unwrap_or_else(PoisonError::into_inner).take();
            if let Some(mut c) = taken { c.wait().ok(); }
            tx.send(()).ok();
        });
        if spawned.is_ok() { rx.recv_timeout(REAP_WAIT).ok(); return; }
        let taken = slot.lock().unwrap_or_else(PoisonError::into_inner).take();
        if let Some(mut c) = taken {
            let deadline = Instant::now() + REAP_WAIT;
            while matches!(c.try_wait(), Ok(None)) {
                let rem = deadline.saturating_duration_since(Instant::now());
                if rem.is_zero() { break; }
                std::thread::sleep(rem.min(Duration::from_millis(10)));
            }
        }
    }
}

#[cfg(windows)]
fn wait_exit_or_terminate(mut child: Child, group: os_proc::ChildGroup, timeout: Duration) -> Option<ExitStatus> {
    if wait_process_timeout(&child, timeout) && let Some(status) = child.try_wait().ok().flatten() {
        drop(child);
        group.finish();
        return Some(status);
    }
    group.terminate_and_reap(child);
    None
}

/// Waits up to `timeout` via `os_proc::wait_unreaped` on a reaper thread (0 Hz), keeping `Child` in
/// `slot` until that thread reaps it so a timeout kill cannot race with PID recycling.
#[cfg(unix)]
fn wait_exit_or_terminate(child: Child, group: os_proc::ChildGroup, timeout: Duration) -> Option<ExitStatus> {
    let pid = child.id();
    let slot = std::sync::Arc::new(std::sync::Mutex::new(Some(child)));
    let watcher = slot.clone();
    let (tx, rx) = mpsc::channel();
    let spawned = std::thread::Builder::new().name("opencode-browser-reap".into()).spawn(move || {
        os_proc::wait_unreaped(pid);
        let status = loop {
            let next = {
                let mut guard = watcher.lock().unwrap_or_else(PoisonError::into_inner);
                let Some(child) = guard.as_mut() else { break None };
                match child.try_wait() {
                    Ok(Some(status)) => Some((Some(status), guard.take(), false)),
                    Ok(None) => None,
                    Err(err) if err.kind() == std::io::ErrorKind::Interrupted => continue,
                    Err(err) => {
                        let reap = err.raw_os_error() != Some(libc::ECHILD);
                        if reap { kill_unix_group(pid, child); }
                        Some((None, guard.take(), reap))
                    }
                }
            };
            if let Some((status, child, reap)) = next {
                if reap && let Some(mut child) = child { child.wait().ok(); }
                break status;
            }
            std::thread::sleep(Duration::from_millis(50)); // Only if `waitid` returned early without exit.
        };
        tx.send(status).ok();
    });
    if spawned.is_err() {
        if let Some(child) = slot.lock().unwrap_or_else(PoisonError::into_inner).take() {
            group.terminate_and_reap(child);
        }
        return None;
    }
    if let Ok(status) = rx.recv_timeout(timeout) { group.finish(); return status; }
    let killed = slot.lock().unwrap_or_else(PoisonError::into_inner).as_mut().is_some_and(|c| {
        kill_unix_group(pid, c);
        true
    });
    let status = rx.recv_timeout(REAP_WAIT).ok().flatten();
    group.finish();
    if killed { None } else { status }
}

fn exit_fault(mut child: Child, mut group: os_proc::ChildGroup, engine: &Installed) -> Fault {
    #[cfg(not(target_os = "macos"))]
    let _ = engine;
    // Unregister from the live kill map before `try_wait` can reap `child`.
    group.unregister_before_reap();
    let status = match child.try_wait() {
        Ok(Some(status)) => { drop(child); group.finish(); Some(status) }
        Err(_) => { group.terminate_and_reap(child); None }
        Ok(None) => wait_exit_or_terminate(child, group, Duration::from_secs(2)),
    };
    let code = status.and_then(|s| s.code()).map(|c| c as u32);
    if let Some(code) = code {
        std::io::Write::write_fmt(&mut std::io::stderr(), format_args!("browser engine: ended while starting with exit code {code:#010x}\n")).ok();
    }
    #[cfg(target_os = "macos")]
    if code.is_none() {
        let sig = status.and_then(|s| std::os::unix::process::ExitStatusExt::signal(&s)).unwrap_or(0);
        if sig != 0 {
            std::io::Write::write_fmt(&mut std::io::stderr(), format_args!("browser engine: ended while starting with signal {sig}\n")).ok();
        }
        if sig == libc::SIGKILL && macos_bundle_damaged(engine) {
            return Fault::Damaged(sig as u32);
        }
    }
    match code {
        Some(c) if out_of_memory(c) => Fault::OutOfMemory,
        // STATUS_INVALID_IMAGE_FORMAT, STATUS_DLL_NOT_FOUND, STATUS_ENTRYPOINT_NOT_FOUND.
        Some(c @ (0xC000_007B | 0xC000_0135 | 0xC000_0139)) if cfg!(windows) => Fault::Damaged(c),
        // STATUS_INVALID_IMAGE_HASH: code integrity refused one of its files.
        Some(0xC000_0428) if cfg!(windows) => Fault::Prevented(format!("exit code {:#010x}", 0xC000_0428u32)),
        code => Fault::Exited(code),
    }
}

#[cfg(target_os = "macos")]
fn macos_bundle_damaged(engine: &Installed) -> bool {
    let Some(version) = engine.version else { return false };
    let Some(root) = installer::try_engines_root() else { return false };
    let bundle = root.join(version.to_string()).join(installer::ENGINE_BUNDLE_NAME);
    let Some(trust) = crate::source::current_trust() else { return false };
    crate::trust::verify_bundle(&trust, &bundle).is_err()
}

fn discard(engine: &Installed) {
    if let (Some(version), Some(root)) = (engine.version, installer::try_engines_root()) {
        installer::discard(&root, version);
        crate::cef_runtime::discard(&root, version.cef);
    }
}

/// Blocks until the engine has stopped running WITHOUT reaping `child` on Unix (`WNOWAIT`) or
/// closing its process handle on Windows, keeping `child.id()` reserved by the OS until callers
/// invalidate recorded PIDs. On Windows, waits on the main thread (~20 ms vs 12-60 s kernel teardown).
fn wait_until_exited(child: &Child) -> Option<Ended> {
    #[cfg(windows)]
    {
        if let Some(thread) = os_proc::main_thread(child.id()) {
            return os_proc::wait(thread).map(Ended::Code);
        }
        os_proc::wait_process_handle(child);
    }
    #[cfg(unix)]
    os_proc::wait_unreaped(child.id());
    None
}

fn reap_child(child: &mut Child, pre_ended: Option<Ended>) -> Option<Ended> {
    if let Some(ended) = pre_ended {
        return Some(ended);
    }
    let status = child.wait().ok()?;
    #[cfg(unix)]
    if let Some(signal) = std::os::unix::process::ExitStatusExt::signal(&status) {
        return Some(Ended::Signal(signal));
    }
    status.code().map(|c| Ended::Code(c as u32))
}

/// Ends spawned engine instance `sidecar` at once (Retry, when it stopped answering).
pub(crate) fn kill_sidecar(sidecar: os_proc::SidecarId) {
    os_proc::kill(sidecar);
}

/// Waits up to `graceful_wait` for spawned engine instance `sidecar` to exit cleanly; if that
/// exact instance is still alive when the wait elapses (or `graceful_wait` is zero), kills its
/// process tree and waits briefly for its watcher thread to finish reaping it.
pub(crate) fn wait_exit_or_kill(sidecar: os_proc::SidecarId, graceful_wait: Duration) {
    os_proc::wait_exit_or_kill(sidecar, graceful_wait);
}

pub(super) fn out_of_memory(code: u32) -> bool {
    #[cfg(windows)]
    return matches!(code, 0xC000_0017 | 0xC000_012D | 0xE000_0008)
        || (matches!(code, 0xC000_00FD | 0xC000_0409) && os_proc::commit_short());
    #[cfg(not(windows))]
    {
        let _ = code;
        false
    }
}
