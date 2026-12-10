//! Sidecar engine process launch, socket path preparation, fault classification, and OS teardown.

use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
#[cfg(windows)]
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{PoisonError, mpsc};
use std::time::Duration;

use rune::time::Instant;

use super::{Link, UnixStream, WireResult, lost, wire_stream};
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

/// The engine at `bin`, serving `sock` and keeping its sign-ins in `profile`, in the app's
/// language. On Windows it renders on the GPU Rune draws this app's windows with, so its frames
/// open there.
fn engine_command(bin: &Path, sock: &Path, profile: &Path, extension_args: &[String]) -> Command {
    let mut cmd = Command::new(bin);
    cmd.arg("--socket")
        .arg(sock)
        .arg("--lang")
        .arg(chromium_locale(opencode_i18n::locale().id()))
        .env(profile::PROFILE_ENV, profile);
    for spec in extension_args {
        cmd.arg("--extension").arg(spec);
    }
    // Pipe stderr to a bounded host drain thread (or inherit when tracing) so panics, bind errors,
    // and Chromium fatal messages are preserved without leaking a writable file handle to children.
    cmd.stdin(Stdio::null()).stdout(Stdio::piped()).stderr(engine_log::stderr_stdio());
    #[cfg(windows)]
    if let Some((high, low)) = rune::native_surface::windows::adapter_luid() {
        cmd.arg("--adapter-luid").arg(format!("{high},{low}"));
    }
    #[cfg(target_os = "linux")]
    if let Some(node) = crate::dmabuf::device() {
        cmd.arg("--dmabuf-device").arg(node);
    }
    cmd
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
            if entry.file_name().to_str().is_some_and(is_numeric_sibling) {
                let path = entry.path();
                if std::fs::symlink_metadata(&path)
                    .is_ok_and(|m| !m.is_dir() && !m.file_type().is_symlink() && m.len() == 0)
                {
                    std::fs::remove_file(path).ok();
                }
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
) {
    if !link.current() {
        return;
    }
    profile::wait_until_free(profile, profile::UNLOCK_WAIT);
    if !link.current() {
        return;
    }
    let spawn_sock = prepare_spawn_socket(sock, profile);
    let mut link = link.clone();
    link.sock = spawn_sock.clone();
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
        &format!("gen={} spawn bin={} sock={}", link.generation, engine.bin.display(), spawn_sock.display()),
    );
    let mut child = match engine_command(&engine.bin, &spawn_sock, profile, &link.extension_args).spawn() {
        Ok(child) => child,
        Err(e) => {
            let fault = spawn_fault(&e);
            engine_log::log(Some(profile), &format!("gen={} spawn-err fault={fault} os_err={e}", link.generation));
            return fail_spawn(&link, engine, fault);
        }
    };
    if let Some(stderr) = child.stderr.take() {
        link.stderr = Some(engine_log::capture_stderr(stderr, profile.to_path_buf()));
    }
    let Some(stdout) = child.stdout.take() else {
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
        child.kill().ok();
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
            let fault = exit_fault(&mut child, engine);
            engine_log::log(
                Some(profile),
                &format!(
                    "gen={} pid={} exited-before-listen after {}ms fault={fault}{}",
                    link.generation,
                    child.id(),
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
            child.kill().ok();
            std::fs::remove_file(&spawn_sock).ok();
            return link.set(EngineStatus::Failed(Fault::Hung.into()));
        }
    }
    rune::marks::mark("browser.engine.listening");
    if !link.current() {
        return;
    }
    match UnixStream::connect(&spawn_sock) {
        Ok(stream) => match wire_stream(stream, mach_service, &link, ConnectOrigin::Spawned) {
            WireResult::Attached => {}
            // Do not kill `child`: on `Stale` a newer generation may already be using it on the
            // same socket, and on `Failed` a newer generation may attach once `lost` released
            // `shared`. An unused engine exits on its own after `RECONNECT_GRACE`.
            WireResult::Stale | WireResult::Failed => return,
        },
        Err(e) => {
            engine_log::log(
                Some(profile),
                &format!("gen={} pid={} connect-failed sock={} err={e}", link.generation, child.id(), spawn_sock.display()),
            );
            if link.current() {
                child.kill().ok();
                std::fs::remove_file(&spawn_sock).ok();
            }
            let stderr = link.stderr.as_ref().and_then(engine_log::StderrTail::brief);
            return link.set(EngineStatus::Failed(Fault::Stopped { ended: None, stderr }.into()));
        }
    }
    let pid = child.id();
    link.shared.lock().unwrap_or_else(PoisonError::into_inner).step(EngineEvent::ProcessSpawned {
        generation: link.generation,
        pid,
    });
    std::thread::Builder::new()
        .name("opencode-browser-watch".into())
        .spawn(move || {
            let ended = wait_for_end(&mut child);
            link.shared.lock().unwrap_or_else(PoisonError::into_inner).step(EngineEvent::ProcessExited {
                generation: link.generation,
                pid,
            });
            lost(&link, ended);
            drop(child);
        })
        .ok();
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

fn exit_fault(child: &mut Child, engine: &Installed) -> Fault {
    #[cfg(not(target_os = "macos"))]
    let _ = engine;
    let status = (0..40)
        .find_map(|_| match child.try_wait() {
            Ok(Some(status)) => Some(Some(status)),
            Ok(None) => {
                std::thread::sleep(Duration::from_millis(50));
                None
            }
            Err(_) => Some(None),
        })
        .flatten();
    if status.is_none() {
        child.kill().ok();
    }
    let code = status.and_then(|s| s.code()).map(|c| c as u32);
    if let Some(code) = code {
        eprintln!("browser engine: ended while starting with exit code {code:#010x}");
    }
    #[cfg(target_os = "macos")]
    if code.is_none() {
        let sig = status.and_then(|s| std::os::unix::process::ExitStatusExt::signal(&s)).unwrap_or(0);
        if sig != 0 {
            eprintln!("browser engine: ended while starting with signal {sig}");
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

/// Blocks until the engine has stopped running. On Windows that's its main thread's end (~20 ms
/// on crash/kill, whereas process/socket teardown can hold in the kernel for 12-60 s, and all
/// engine work runs on its main thread).
fn wait_for_end(child: &mut Child) -> Option<Ended> {
    #[cfg(windows)]
    if let Some(thread) = os_proc::main_thread(child.id()) {
        return os_proc::wait(thread).map(Ended::Code);
    }
    let status = child.wait().ok()?;
    #[cfg(unix)]
    if let Some(signal) = std::os::unix::process::ExitStatusExt::signal(&status) {
        return Some(Ended::Signal(signal));
    }
    status.code().map(|c| Ended::Code(c as u32))
}

/// Ends the engine process with `pid` at once (Retry, when it stopped answering).
pub(crate) fn kill_pid(pid: u32) {
    os_proc::kill(pid);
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

#[allow(unsafe_code)]
mod os_proc {
    #[cfg(windows)]
    use windows::Win32::Foundation::{CloseHandle, FILETIME, HANDLE};

    /// The engine's main thread: of its threads, the one created first (with the process).
    #[cfg(windows)]
    pub(super) fn main_thread(pid: u32) -> Option<HANDLE> {
        use windows::Win32::System::Diagnostics::ToolHelp::{
            CreateToolhelp32Snapshot, TH32CS_SNAPTHREAD, THREADENTRY32, Thread32First, Thread32Next,
        };
        use windows::Win32::System::Threading::{
            GetThreadTimes, OpenThread, THREAD_QUERY_LIMITED_INFORMATION, THREAD_SYNCHRONIZE,
        };
        // SAFETY: the snapshot and every thread handle but the one returned are closed here;
        // `entry` and the times are ours to fill.
        unsafe {
            let snap = CreateToolhelp32Snapshot(TH32CS_SNAPTHREAD, 0).ok()?;
            let mut entry = THREADENTRY32 { dwSize: std::mem::size_of::<THREADENTRY32>() as u32, ..Default::default() };
            let mut first: Option<(u64, HANDLE)> = None;
            let mut more = Thread32First(snap, &mut entry).is_ok();
            while more {
                if entry.th32OwnerProcessID == pid
                    && let Ok(thread) = OpenThread(
                        THREAD_SYNCHRONIZE | THREAD_QUERY_LIMITED_INFORMATION,
                        false,
                        entry.th32ThreadID,
                    )
                {
                    let (mut created, mut a, mut b, mut c) =
                        (FILETIME::default(), FILETIME::default(), FILETIME::default(), FILETIME::default());
                    let at = GetThreadTimes(thread, &mut created, &mut a, &mut b, &mut c)
                        .map(|_| (u64::from(created.dwHighDateTime) << 32) | u64::from(created.dwLowDateTime));
                    match (at, first) {
                        (Ok(at), Some((best, old))) if at < best => {
                            CloseHandle(old).ok();
                            first = Some((at, thread));
                        }
                        (Ok(at), None) => first = Some((at, thread)),
                        _ => {
                            CloseHandle(thread).ok();
                        }
                    }
                }
                more = Thread32Next(snap, &mut entry).is_ok();
            }
            CloseHandle(snap).ok();
            first.map(|(_, thread)| thread)
        }
    }

    #[cfg(windows)]
    /// Waits for the thread's end and returns its exit code (the process's, for its main thread).
    pub(super) fn wait(thread: HANDLE) -> Option<u32> {
        use windows::Win32::System::Threading::{GetExitCodeThread, INFINITE, WaitForSingleObject};
        // SAFETY: `thread` is ours until it's closed here; `code` is ours to fill.
        unsafe {
            WaitForSingleObject(thread, INFINITE);
            let mut code = 0u32;
            let got = GetExitCodeThread(thread, &mut code).is_ok();
            CloseHandle(thread).ok();
            got.then_some(code)
        }
    }

    /// Whether commit memory is short now: under 512 MB left on the computer, or this process's
    /// job has reached its commit limit.
    #[cfg(windows)]
    pub(super) fn commit_short() -> bool {
        use windows::Win32::System::JobObjects::{
            JOB_OBJECT_LIMIT_JOB_MEMORY, JOBOBJECT_EXTENDED_LIMIT_INFORMATION,
            JobObjectExtendedLimitInformation, QueryInformationJobObject,
        };
        use windows::Win32::System::SystemInformation::{GlobalMemoryStatusEx, MEMORYSTATUSEX};
        // SAFETY: both structures are ours to fill, with their sizes given.
        unsafe {
            let mut status = MEMORYSTATUSEX { dwLength: std::mem::size_of::<MEMORYSTATUSEX>() as u32, ..Default::default() };
            if GlobalMemoryStatusEx(&mut status).is_ok() && status.ullAvailPageFile < 512 << 20 {
                return true;
            }
            let mut job = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
            let size = std::mem::size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32;
            QueryInformationJobObject(None, JobObjectExtendedLimitInformation, (&raw mut job).cast(), size, None).is_ok()
                && job.BasicLimitInformation.LimitFlags.0 & JOB_OBJECT_LIMIT_JOB_MEMORY.0 != 0
                && job.PeakJobMemoryUsed.saturating_add(64 << 20) >= job.JobMemoryLimit
        }
    }

    #[cfg(windows)]
    pub(super) fn kill(pid: u32) {
        use windows::Win32::System::Threading::{OpenProcess, PROCESS_TERMINATE, TerminateProcess};
        // SAFETY: the handle is closed before returning.
        unsafe {
            if let Ok(process) = OpenProcess(PROCESS_TERMINATE, false, pid) {
                TerminateProcess(process, 1).ok();
                CloseHandle(process).ok();
            }
        }
    }

    #[cfg(unix)]
    pub(super) fn kill(pid: u32) {
        if let Ok(pid) = libc::pid_t::try_from(pid) && pid > 0 {
            // SAFETY: `pid > 0` targets a single process (never 0 or a negative process group) and
            // `libc::kill` has no memory preconditions.
            unsafe {
                libc::kill(pid, libc::SIGKILL);
            }
        }
    }
}