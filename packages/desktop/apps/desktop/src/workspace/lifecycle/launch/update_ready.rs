//! macOS and Linux update handoff readiness pipe (`'M'` / `'G'` / `'R'`) and (on macOS)
//! pre-`EventLoop` Launch Services ASN drain for direct launches.
//!
//! - `signal_main_entered`: called once on the main thread right after `--apply-update`,
//!   `--version` (plus Linux `OPENCODE_STAGE_WARM=1` warmup), and (macOS) `--stage-warm` guards —
//!   strictly before `image_pages::ask()`,
//!   `storage::start()`, `single_instance()`, or Wayland/X11/AppKit connect. Reads and scrubs
//!   all handoff env vars (`OPENCODE_UPDATE_READY_FD`, `OPENCODE_UPDATE_WAIT_FD`,
//!   `OPENCODE_UPDATE_PREV_PID`, `OPENCODE_UPDATE_WARMED`, `OPENCODE_UPDATE_STDERR_PIPE`),
//!   sets `FD_CLOEXEC` so no grandchild inherits the pipes, writes `'M'`, and on Linux blocks on
//!   `OPENCODE_UPDATE_WAIT_FD` for the supervisor's `'G'` wake token (exiting cleanly via
//!   `_exit(0)` on EOF/error without touching storage or display).
//! - `drain_prev_pid_asn` (macOS): ensures any residual Launch Services ASN for the exited
//!   previous PID is gone before AppKit registers this process.
//! - `signal_first_frame_ready`: called from `on_frame_drawn` right after Frame 1 presents;
//!   atomically takes `READY_FD`, writes `'R'`, and closes it so the supervisor can finalize and
//!   retire the displaced previous build.

#![allow(unsafe_code)]

use std::io;
use std::sync::atomic::{AtomicBool, AtomicI32, Ordering};
#[cfg(target_os = "macos")]
use std::sync::atomic::AtomicU32;

/// `<sys/fcntl.h>`: `#define F_SETNOSIGPIPE 73` (omitted from `libc 0.2`).
#[cfg(target_os = "macos")]
const F_SETNOSIGPIPE: libc::c_int = 73;

static READY_FD: AtomicI32 = AtomicI32::new(-1);
#[cfg(target_os = "macos")]
static PREV_PID: AtomicU32 = AtomicU32::new(0);
static UPDATE_WARMED: AtomicBool = AtomicBool::new(false);

/// Reads update-handoff environment variables while single-threaded, secures and writes `'M'` to
/// the readiness pipe fd, waits on Linux's `'G'` handover gate if provided, and scrubs the
/// handoff env vars so spawned children never inherit them.
pub(crate) fn signal_main_entered() {
    #[cfg(target_os = "macos")]
    if let Some(prev) = std::env::var_os("OPENCODE_UPDATE_PREV_PID") {
        if let Some(pid) = prev.to_str().and_then(|s| s.parse::<u32>().ok()).filter(|&p| p != 0) {
            PREV_PID.store(pid, Ordering::Release);
        }
        // SAFETY: called once on the main thread at startup before any worker thread is spawned.
        unsafe { std::env::remove_var("OPENCODE_UPDATE_PREV_PID") };
    }
    #[cfg(target_os = "linux")]
    if std::env::var_os("OPENCODE_UPDATE_PREV_PID").is_some() {
        // SAFETY: called once on the main thread at startup before any worker thread is spawned.
        unsafe { std::env::remove_var("OPENCODE_UPDATE_PREV_PID") };
    }

    if let Some(warmed) = std::env::var_os("OPENCODE_UPDATE_WARMED") {
        if warmed == "1" {
            UPDATE_WARMED.store(true, Ordering::Release);
        }
        // SAFETY: called once on the main thread at startup before any worker thread is spawned.
        unsafe { std::env::remove_var("OPENCODE_UPDATE_WARMED") };
    }

    #[cfg(target_os = "linux")]
    let wait_fd: Option<libc::c_int> = {
        let raw = std::env::var_os("OPENCODE_UPDATE_WAIT_FD");
        // SAFETY: called once on the main thread at startup before any worker thread is spawned.
        unsafe { std::env::remove_var("OPENCODE_UPDATE_WAIT_FD") };
        raw.and_then(|v| v.to_str().and_then(|s| s.parse::<i32>().ok()))
            .filter(|&f| f >= 3)
    };
    #[cfg(target_os = "linux")]
    let detach_stderr_pipe: bool = {
        let raw = std::env::var_os("OPENCODE_UPDATE_STDERR_PIPE");
        // SAFETY: called once on the main thread at startup before any worker thread is spawned.
        unsafe { std::env::remove_var("OPENCODE_UPDATE_STDERR_PIPE") };
        raw.is_some_and(|v| v == "1")
    };

    let Some(raw_fd) = std::env::var_os("OPENCODE_UPDATE_READY_FD") else {
        #[cfg(target_os = "linux")]
        if let Some(wfd) = wait_fd {
            // SAFETY: unused wait fd closed once before continuing.
            unsafe { libc::close(wfd) };
        }
        return;
    };
    // SAFETY: called once on the main thread at startup before any worker thread is spawned.
    unsafe { std::env::remove_var("OPENCODE_UPDATE_READY_FD") };
    let Some(fd) = raw_fd.to_str().and_then(|s| s.parse::<i32>().ok()).filter(|&f| f >= 3) else {
        #[cfg(target_os = "linux")]
        if let Some(wfd) = wait_fd {
            // SAFETY: unused wait fd closed once before continuing.
            unsafe { libc::close(wfd) };
        }
        return;
    };

    // SAFETY: `fd >= 3` was explicitly handed to this process via `OPENCODE_UPDATE_READY_FD`;
    // `FD_CLOEXEC` prevents sidecar/shell children from inheriting the readiness pipe,
    // `O_NONBLOCK` keeps writes non-blocking, and closed-peer writes return `EPIPE`.
    unsafe {
        #[cfg(target_os = "linux")]
        let _ = libc::signal(libc::SIGPIPE, libc::SIG_IGN);
        let _ = libc::fcntl(fd, libc::F_SETFD, libc::FD_CLOEXEC);
        let flags = libc::fcntl(fd, libc::F_GETFL);
        if flags >= 0 {
            let _ = libc::fcntl(fd, libc::F_SETFL, flags | libc::O_NONBLOCK);
        }
        #[cfg(target_os = "macos")]
        let _ = libc::fcntl(fd, F_SETNOSIGPIPE, 1);
        #[cfg(target_os = "linux")]
        if let Some(wfd) = wait_fd {
            let _ = libc::fcntl(wfd, libc::F_SETFD, libc::FD_CLOEXEC);
        }
    }

    if !write_ready_byte(fd, b'M') {
        // SAFETY: peer already closed or fd invalid; close once and do not retain.
        unsafe { libc::close(fd) };
        #[cfg(target_os = "linux")]
        if let Some(wfd) = wait_fd {
            // SAFETY: supervisor aborted before handover; exit cleanly without touching storage.
            unsafe {
                libc::close(wfd);
                libc::_exit(0);
            }
        }
        return;
    }

    #[cfg(target_os = "linux")]
    if let Some(wfd) = wait_fd {
        let go = read_go_token(wfd);
        // SAFETY: `wfd` is uniquely owned here and closed immediately after reading the wake token.
        unsafe { libc::close(wfd) };
        if !go {
            // SAFETY: supervisor aborted while we were parked; exit cleanly before storage/display.
            unsafe {
                libc::close(fd);
                libc::_exit(0);
            }
        }
        if detach_stderr_pipe {
            redirect_stderr_to_devnull();
        }
    }

    READY_FD.store(fd, Ordering::Release);
    rune::marks::mark("update.ready.main");
}

#[cfg(target_os = "linux")]
fn read_go_token(fd: libc::c_int) -> bool {
    let mut byte = [0u8; 1];
    loop {
        // SAFETY: `fd` is our open blocking wait-gate pipe read descriptor.
        let n = unsafe { libc::read(fd, byte.as_mut_ptr().cast(), 1) };
        if n == 1 {
            return byte[0] == b'G';
        }
        if n < 0 && io::Error::last_os_error().raw_os_error() == Some(libc::EINTR) {
            continue;
        }
        return false;
    }
}

#[cfg(target_os = "linux")]
fn redirect_stderr_to_devnull() {
    // Replaces fd 2 (the supervisor's pre-'M' capture pipe) with `/dev/null` so C libraries never
    // hit broken-pipe SIGPIPE after the supervisor exits.
    let _ = redirect_fd_to_devnull(2, false);
}

/// Whether the update supervisor already issued page-cache prewarm (`F_RDADVISE` / `fadvise`).
pub(crate) fn update_warmed() -> bool {
    UPDATE_WARMED.load(Ordering::Acquire)
        || std::env::var_os("OPENCODE_UPDATE_WARMED").is_some_and(|v| v == "1")
}

/// Ensures Launch Services has retired the previous app PID's ASN before `EventLoop::build()`.
#[cfg(target_os = "macos")]
pub(crate) fn drain_prev_pid_asn() {
    let prev_pid = PREV_PID.swap(0, Ordering::AcqRel);
    if prev_pid == 0 || prev_pid == std::process::id() {
        return;
    }
    opencode_feature_updater::apply::drain_prev_pid_asn(prev_pid);
    rune::marks::mark("update.prev_asn_drained");
}

/// Signals Frame 1 presentation (`'R'`) to the waiting update supervisor and closes the pipe fd.
/// Fast-paths on a single relaxed load after Frame 1; idempotent across multi-window restores.
pub(crate) fn signal_first_frame_ready() {
    if READY_FD.load(Ordering::Relaxed) < 3 {
        return;
    }
    let fd = READY_FD.swap(-1, Ordering::AcqRel);
    if fd < 3 {
        return;
    }
    let _ = write_ready_byte(fd, b'R');
    // SAFETY: `fd` was uniquely taken from `READY_FD` via `swap(-1)` and is closed once here.
    unsafe { libc::close(fd) };
    rune::marks::mark("update.ready.frame");
}

fn write_ready_byte(fd: libc::c_int, byte: u8) -> bool {
    let buf = [byte];
    let mut again_retries = 0u8;
    loop {
        // SAFETY: `fd` is the owned readiness pipe write descriptor and `buf` is a 1-byte slice.
        let n = unsafe { libc::write(fd, buf.as_ptr().cast(), 1) };
        if n == 1 {
            return true;
        }
        if n < 0 {
            match io::Error::last_os_error().raw_os_error() {
                Some(libc::EINTR) => continue,
                Some(libc::EAGAIN) if again_retries < 8 => {
                    again_retries += 1;
                    std::thread::sleep(std::time::Duration::from_millis(1));
                    continue;
                }
                _ => return false,
            }
        }
        return false;
    }
}

/// macOS: `opencode-desktop --stage-warm`, spawned while staging/adopting a bundle. Intercepted
/// before `NSApplication` / WindowServer: prints version, arms a hard 3 s `_exit(0)` watchdog,
/// probes `MTLCreateSystemDefaultDevice` directly (exiting if null so headless VMs never hit
/// WindowServer fallbacks), pre-compiles `Bgra8Unorm` Metal PSOs via `prewarm_gpu_with`, and exits.
#[cfg(target_os = "macos")]
pub fn stage_warm_if_asked() {
    if std::env::args().nth(1).as_deref() != Some("--stage-warm") {
        return;
    }
    let mut stdout = std::io::stdout();
    let _ = std::io::Write::write_fmt(
        &mut stdout,
        format_args!(
            "opencode-rune {} ({})\n",
            crate::updater::build_version(),
            crate::updater::build_channel(),
        ),
    );
    let _ = std::io::Write::flush(&mut stdout);
    std::thread::Builder::new()
        .name("stage-warm-watchdog".into())
        .spawn(|| {
            std::thread::sleep(std::time::Duration::from_secs(3));
            // SAFETY: hard 3 s deadline so stalled Metal IPC never hangs background staging.
            unsafe { libc::_exit(0) };
        })
        .ok();
    if !has_default_metal_device() {
        std::process::exit(0);
    }
    let (tx, rx) = std::sync::mpsc::sync_channel::<()>(1);
    rune::prewarm_gpu_with(move |_gpu| {
        tx.send(()).ok();
    });
    match rx.recv_timeout(std::time::Duration::from_secs(3)) {
        Ok(()) | Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => std::process::exit(0),
        // SAFETY: bounded exit if `MTLCompilerService` stalls so background staging never hangs.
        Err(std::sync::mpsc::RecvTimeoutError::Timeout) => unsafe { libc::_exit(0) },
    }
}

#[cfg(target_os = "linux")]
fn redirect_fd_to_devnull(target_fd: libc::c_int, cloexec: bool) -> bool {
    // SAFETY: atomically replaces `target_fd` with `/dev/null` via `dup3` (handling
    // `devnull == target_fd` without `EINVAL`) and closes the temporary descriptor.
    unsafe {
        let devnull = libc::open(c"/dev/null".as_ptr(), libc::O_WRONLY | libc::O_CLOEXEC);
        if devnull < 0 {
            return false;
        }
        if devnull == target_fd {
            if !cloexec {
                let _ = libc::fcntl(target_fd, libc::F_SETFD, 0);
            }
            return true;
        }
        let flags = if cloexec { libc::O_CLOEXEC } else { 0 };
        let rc = libc::dup3(devnull, target_fd, flags);
        let _ = libc::close(devnull);
        rc >= 0
    }
}

/// Checks for a Linux DRM render node (`/dev/dri/renderD*`) without connecting to Wayland or X11.
#[cfg(target_os = "linux")]
fn has_drm_render_node() -> bool {
    let Ok(entries) = std::fs::read_dir("/dev/dri") else {
        return false;
    };
    entries.flatten().any(|entry| {
        entry
            .file_name()
            .to_str()
            .is_some_and(|name| name.starts_with("renderD"))
            && entry
                .metadata()
                .is_ok_and(|m| std::os::unix::fs::FileTypeExt::is_char_device(&m.file_type()))
    })
}

/// Linux: invoked by `print_version_if_asked()` right after writing and flushing the `--version`
/// line when background update staging sets `OPENCODE_STAGE_WARM=1`.
///
/// Using `--version` + `OPENCODE_STAGE_WARM=1` (instead of a new CLI flag) keeps mixed-version
/// rollbacks (`v2 -> v1`) completely safe: any older binary that predates stage warming still
/// handles `--version` and exits 0 cleanly without ever booting a GUI window.
#[cfg(target_os = "linux")]
pub(super) fn stage_warm_on_version_if_asked() {
    use std::ffi::OsStr;
    use std::time::Duration;

    if std::env::var_os("OPENCODE_STAGE_WARM").as_deref() != Some(OsStr::new("1")) {
        return;
    }
    // SAFETY: called once on the main thread inside `--version` before any worker thread is
    // spawned; scrub the env var, ignore SIGPIPE, and redirect stdout to `/dev/null` (`O_CLOEXEC`)
    // after flushing the exact version line so fontconfig/Vulkan/Mesa can never pollute stdout.
    unsafe {
        std::env::remove_var("OPENCODE_STAGE_WARM");
        libc::signal(libc::SIGPIPE, libc::SIG_IGN);
    }
    if !redirect_fd_to_devnull(1, true) {
        std::process::exit(0);
    }

    if std::thread::Builder::new()
        .name("stage-warm-watchdog".into())
        .spawn(|| {
            std::thread::sleep(Duration::from_secs(3));
            // SAFETY: hard 3 s deadline so stalled fontconfig or GPU/Vulkan IPC never hangs
            // background staging.
            unsafe { libc::_exit(0) };
        })
        .is_err()
    {
        std::process::exit(0);
    }

    let deadline = rune::time::Instant::now() + Duration::from_millis(2500);
    let _ = rune::warm_gpu_cache();

    let gpu_rx = if has_drm_render_node()
        && std::env::var_os("RUNE_CPU_FIRST").as_deref() != Some(OsStr::new("only"))
    {
        let (tx, rx) = std::sync::mpsc::sync_channel::<()>(1);
        rune::warm_gpu_with(rune::wgpu::Features::empty(), move |_dev| {
            tx.send(()).ok();
        });
        Some(rx)
    } else {
        None
    };

    // Kick off best-effort background fallback-font mmap preloading, then synchronously enumerate
    // `installed_families()` so fontconfig's system collection finishes building before exit.
    rune::text::prewarm_system_fonts();
    let _ = rune::text::installed_families();

    if let Some(rx) = gpu_rx {
        let remaining = deadline.saturating_duration_since(rune::time::Instant::now());
        if !remaining.is_zero() {
            let _ = rx.recv_timeout(remaining);
        }
        // SAFETY: stdout is already flushed and redirected to `/dev/null` and no user storage was
        // opened; `_exit(0)` avoids driver atexit teardown hangs after headless Vulkan warm-up.
        unsafe { libc::_exit(0) };
    }
    std::process::exit(0);
}
#[cfg(target_os = "macos")]
fn has_default_metal_device() -> bool {
    #[link(name = "Metal", kind = "framework")]
    unsafe extern "C" { fn MTLCreateSystemDefaultDevice() -> *mut std::ffi::c_void; }
    #[link(name = "objc")]
    unsafe extern "C" { fn objc_release(obj: *mut std::ffi::c_void); }
    // SAFETY: `MTLCreateSystemDefaultDevice` returns null or a +1 retained `id<MTLDevice>`;
    // when non-null we immediately balance ownership with `objc_release`.
    unsafe {
        let dev = MTLCreateSystemDefaultDevice();
        if dev.is_null() { return false; }
        objc_release(dev);
        true
    }
}