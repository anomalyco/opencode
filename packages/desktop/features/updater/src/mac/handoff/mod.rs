//! Native macOS `opencode-desktop --apply-update …` Mach-O handoff helper.
//!
//! Spawned detached from the staged `.app`'s own pre-warmed executable (`--stage-warm` already
//! cleared AMFI/syspolicyd and compiled Metal PSOs during staging) and intercepted at the top of
//! `run_native()` before `NSApplication` initializes (zero Dock icon):
//!
//! 1. Starts background `F_RDADVISE` page-cache warming (`__TEXT` head + `__DATA_CONST` + layer
//!    dylibs + eager fonts + profile SQLite/WAL/handoff files) overlapping with `on_quit`.
//! 2. Waits for the exiting PID with `kqueue(EVFILT_PROC, NOTE_EXIT)` (~50 µs wake).
//! 3. Atomically swaps the staged `.app` into `dest` via `renamex_np(RENAME_SWAP)`.
//! 4. Relaunches directly via `posix_spawn` (`spawn.rs`) with a 2-stage `'M'`/`'R'` readiness
//!    pipe watchdog (5 s timeout), falling back to `NSWorkspace` if `posix_spawn` fails before
//!    `'M'`, and rolling back with a second `RENAME_SWAP` if the new build crashes/hangs before
//!    Frame 1 (`'R'`) or if fallback launch also fails.
//! 5. Runs `LSRegisterURL` off the critical path after Frame 1 is live, logs microsecond
//!    milestones to `<updates>/apply-timing.json` and `<updates>/apply.log`, and deletes the
//!    displaced previous `.app` and `ready-*` directory only after the replacement is live.

#![allow(unsafe_code)]

use std::ffi::OsString;
use std::fs::OpenOptions;
use std::io::{self, Write as _};
use std::path::PathBuf;
use std::time::{Duration, Instant};

use super::{bundle, receipt};

mod ls_fallback;
mod spawn;
mod warm;

pub(super) use ls_fallback::current_app_is_active;
pub use ls_fallback::drain_prev_pid_asn;

use self::spawn::{SpawnPlan, WatchdogOutcome};
use self::warm::WarmDone;

const EXIT_WAIT_TIMEOUT: Duration = Duration::from_secs(30);
const FALLBACK_SURVIVAL_WINDOW: Duration = Duration::from_millis(500);

/// Intercepts `opencode-desktop --apply-update …` before `NSApplication` initializes and exits
/// directly with the helper's status code. `data_dir` resolves the profile's data directory for
/// best-effort `F_RDADVISE` page-cache prefetching beside `wait_for_exit`.
pub fn run_if_asked(data_dir: impl FnOnce() -> Option<PathBuf>) {
    if std::env::args().nth(1).as_deref() == Some("--apply-update") {
        std::process::exit(run(data_dir()));
    }
}

#[derive(Default)]
struct Args {
    wait: u32,
    dest: PathBuf,
    staged: PathBuf,
    ready_dir: PathBuf,
    exe_rel: PathBuf,
    version: String,
    sha256: String,
    updates: PathBuf,
    relaunch: bool,
    no_activate: bool,
    rest: Vec<OsString>,
}

fn parse() -> Option<Args> {
    let mut a = Args::default();
    let mut it = std::env::args_os().skip(2);
    while let Some(flag_os) = it.next() {
        let Some(flag) = flag_os.to_str() else { return None };
        match flag {
            "--wait" => a.wait = it.next()?.to_str()?.parse().ok()?,
            "--dest" => a.dest = it.next()?.into(),
            "--staged" => a.staged = it.next()?.into(),
            "--ready-dir" => a.ready_dir = it.next()?.into(),
            "--exe-rel" => a.exe_rel = it.next()?.into(),
            "--version" => a.version = it.next()?.to_str()?.to_owned(),
            "--sha256" => a.sha256 = it.next()?.to_str()?.to_owned(),
            "--updates" => a.updates = it.next()?.into(),
            "--relaunch" => a.relaunch = true,
            "--no-activate" => a.no_activate = true,
            "--" => {
                a.rest = it.collect();
                break;
            }
            _ => return None,
        }
    }
    let valid = !a.dest.as_os_str().is_empty()
        && !a.staged.as_os_str().is_empty()
        && !a.exe_rel.as_os_str().is_empty()
        && !a.updates.as_os_str().is_empty();
    valid.then_some(a)
}

pub(super) fn now_realtime_us() -> u64 {
    let mut ts = libc::timespec { tv_sec: 0, tv_nsec: 0 };
    // SAFETY: `ts` is a valid writable `libc::timespec`.
    if unsafe { libc::clock_gettime(libc::CLOCK_REALTIME, &mut ts) } == 0 && ts.tv_sec >= 0 {
        (ts.tv_sec as u64)
            .saturating_mul(1_000_000)
            .saturating_add((ts.tv_nsec.max(0) as u64) / 1_000)
    } else {
        0
    }
}

struct Timing {
    updates: PathBuf,
    pid: u32,
    wait_pid: u32,
    version: String,
    relaunch: bool,
    started_mono: Instant,
    entered_us: u64,
    swapped_via: Option<&'static str>,
    launched_via: Option<&'static str>,
    marks: Vec<(&'static str, u64, u64)>,
}

impl Timing {
    fn new(a: &Args) -> Self {
        let mut t = Self {
            updates: a.updates.clone(),
            pid: std::process::id(),
            wait_pid: a.wait,
            version: a.version.clone(),
            relaunch: a.relaunch,
            started_mono: Instant::now(),
            entered_us: now_realtime_us(),
            swapped_via: None,
            launched_via: None,
            marks: Vec::with_capacity(12),
        };
        t.marks.push(("helper.entered", t.entered_us, 0));
        t
    }

    fn mark(&mut self, name: &'static str) {
        let wall_us = now_realtime_us();
        let delta_us = self.started_mono.elapsed().as_micros() as u64;
        self.marks.push((name, wall_us, delta_us));
    }

    fn log(&self, line: &str) {
        std::fs::create_dir_all(&self.updates).ok();
        if let Ok(mut f) = OpenOptions::new().create(true).append(true).open(self.updates.join("apply.log")) {
            writeln!(f, "[pid {}] {line} [+{} us]", self.pid, self.started_mono.elapsed().as_micros()).ok();
        }
    }

    fn collect_warm(&mut self, warm_done: Option<&WarmDone>) {
        let Some(slot) = warm_done else { return };
        let Ok(mut guard) = slot.try_lock() else { return };
        if let Some((wall_us, delta_us, bytes, files)) = guard.take() {
            self.marks.push(("helper.warm_done", wall_us, delta_us));
            self.log(&format!("prefetched {bytes} bytes across {files} files (done at +{delta_us} us)"));
        }
    }

    fn flush_json(&self, ok: bool, error: Option<&str>) {
        std::fs::create_dir_all(&self.updates).ok();
        let mut marks_wall = serde_json::Map::new();
        let mut marks_delta = serde_json::Map::new();
        for &(name, wall, delta) in &self.marks {
            marks_wall.insert(name.to_owned(), serde_json::Value::from(wall));
            marks_delta.insert(name.to_owned(), serde_json::Value::from(delta));
        }
        let payload = serde_json::json!({
            "pid": self.pid,
            "wait_pid": self.wait_pid,
            "version": self.version,
            "relaunch": self.relaunch,
            "ok": ok,
            "error": error,
            "swapped_via": self.swapped_via,
            "launched_via": self.launched_via,
            "entered_realtime_us": self.entered_us,
            "marks_realtime_us": marks_wall,
            "marks_delta_us": marks_delta,
        });
        let Ok(bytes) = serde_json::to_vec_pretty(&payload) else { return };
        let tmp = self.updates.join(format!("apply-timing.tmp-{}", self.pid));
        if std::fs::write(&tmp, &bytes).is_ok()
            && std::fs::rename(&tmp, self.updates.join("apply-timing.json")).is_err()
        {
            std::fs::remove_file(&tmp).ok();
        }
    }
}

fn force_nsworkspace_launch() -> bool {
    std::env::var_os("OPENCODE_RUNE_UPDATE_LAUNCH").is_some_and(|v| v == "nsworkspace")
}

fn run(data_dir: Option<PathBuf>) -> i32 {
    let Some(a) = parse() else { return 2 };
    let mut timing = Timing::new(&a);
    timing.log(&format!(
        "installing {} from {} into {} (wait pid {}, relaunch={})",
        a.version,
        a.staged.display(),
        a.dest.display(),
        a.wait,
        a.relaunch
    ));

    let warmed = a.relaunch && !warm::is_disabled();
    let warm_done = a.relaunch.then(|| {
        warm::spawn_page_cache_warm(a.staged.clone(), a.exe_rel.clone(), data_dir, timing.started_mono)
    });

    if a.wait != 0 && !wait_for_exit(a.wait, EXIT_WAIT_TIMEOUT) {
        let msg = format!("previous process {} did not exit within {}s", a.wait, EXIT_WAIT_TIMEOUT.as_secs());
        timing.log(&msg);
        receipt::record_apply_failure(&a.updates, &a.version, &msg);
        timing.collect_warm(warm_done.as_ref());
        timing.flush_json(false, Some(&msg));
        return 1;
    }
    timing.mark("helper.old_exited");
    timing.log(&format!("process {} exited", a.wait));

    let swapped = match bundle::swap_atomic(&a.staged, &a.dest) {
        Ok(swapped) => swapped,
        Err(e) => {
            timing.log(&format!("swap failed: {e}"));
            receipt::record_apply_failure(&a.updates, &a.version, &e);
            if a.relaunch {
                ls_fallback::drain_launch_services(a.wait, &a.dest);
                let log = |m: &str| timing.log(m);
                ls_fallback::open_bundle_retrying(&a.dest, &a.rest, !a.no_activate, a.wait, &log).ok();
            }
            timing.collect_warm(warm_done.as_ref());
            timing.flush_json(false, Some(&e));
            return 1;
        }
    };
    timing.swapped_via = Some(swapped.method);
    timing.mark("helper.swapped");
    timing.log(&format!("swapped {} into place via {}", a.version, swapped.method));

    receipt::clear_staged_receipt(&a.updates);
    receipt::clear_apply_failure(&a.updates);
    receipt::write_installed_receipt(&a.updates, &a.dest.join(&a.exe_rel), &a.version, &a.sha256);

    if a.relaunch {
        let clean_args: Vec<OsString> = rune::tooling::without_relaunch_drops(a.rest.clone())
            .into_iter()
            .filter(|arg| !arg.to_str().is_some_and(|s| s.starts_with("-psn_")))
            .collect();
        let ok = if force_nsworkspace_launch() {
            relaunch_via_nsworkspace(&a, &swapped, &clean_args, "nsworkspace", false, warm_done.as_ref(), &mut timing)
        } else {
            relaunch_direct(&a, &swapped, &clean_args, warmed, warm_done.as_ref(), &mut timing)
        };
        if !ok {
            return 1;
        }
    } else {
        ls_fallback::ls_register_bundle(&a.dest);
        timing.mark("helper.ls_registered");
        timing.flush_json(true, None);
    }

    // Post-launch cleanup runs strictly after Frame 1 (`'R'`) or verified NSWorkspace launch so
    // `swapped.old_bundle` remains intact for atomic rollback until the replacement is live.
    std::fs::remove_dir_all(&swapped.old_bundle).ok();
    if !a.ready_dir.as_os_str().is_empty() {
        std::fs::remove_dir_all(&a.ready_dir).ok();
    }
    0
}

fn relaunch_direct(
    a: &Args,
    swapped: &bundle::Swapped,
    clean_args: &[OsString],
    warmed: bool,
    warm_done: Option<&WarmDone>,
    timing: &mut Timing,
) -> bool {
    let killed = spawn::terminate_stale_siblings(a.wait, &a.dest, &swapped.old_bundle, &a.exe_rel);
    if killed > 0 {
        timing.log(&format!("terminated {killed} stale sibling process(es)"));
    }

    let plan = SpawnPlan {
        dest: &a.dest,
        exe_rel: &a.exe_rel,
        args: clean_args,
        wait_pid: a.wait,
        no_activate: a.no_activate,
        warmed,
    };
    let mut spawned_mark = None;
    let mut main_mark = None;
    let mut frame_mark = None;
    let started_mono = timing.started_mono;
    let outcome = spawn::spawn_direct_with_watchdog(
        &plan,
        &mut |_pid| {
            spawned_mark = Some((now_realtime_us(), started_mono.elapsed().as_micros() as u64));
        },
        &mut || {
            main_mark = Some((now_realtime_us(), started_mono.elapsed().as_micros() as u64));
        },
        &mut || {
            frame_mark = Some((now_realtime_us(), started_mono.elapsed().as_micros() as u64));
        },
    );
    if let Some((w, d)) = spawned_mark {
        timing.marks.push(("helper.spawned", w, d));
    }
    if let Some((w, d)) = main_mark {
        timing.marks.push(("helper.ready_main", w, d));
    }
    if let Some((w, d)) = frame_mark {
        timing.marks.push(("helper.ready_frame", w, d));
    }

    match outcome {
        WatchdogOutcome::Ready { pid } => {
            timing.launched_via = Some("posix_spawn");
            timing.log(&format!("posix_spawn launched {} (pid {pid}, Frame 1 live)", a.dest.display()));
            timing.collect_warm(warm_done);
            timing.flush_json(true, None);
            // Off the critical path: refresh Launch Services so Finder/Spotlight see the new version.
            let ls_status = ls_fallback::ls_register_bundle(&a.dest);
            timing.mark("helper.ls_registered");
            if ls_status != 0 {
                timing.log(&format!("post-frame LSRegisterURL returned OSStatus {ls_status}"));
            }
            timing.collect_warm(warm_done);
            timing.flush_json(true, None);
            true
        }
        WatchdogOutcome::FailedBeforeMain(reason) => {
            timing.log(&format!("direct posix_spawn failed before main ({reason}); falling back to NSWorkspace"));
            relaunch_via_nsworkspace(a, swapped, clean_args, "nsworkspace_fallback", true, warm_done, timing)
        }
        WatchdogOutcome::FailedBeforeFirstFrame(reason) => {
            timing.log(&format!("replacement failed before Frame 1 ({reason}); rolling back to previous bundle"));
            rollback_and_reopen(a, swapped, clean_args, &reason, warm_done, timing);
            false
        }
    }
}

fn relaunch_via_nsworkspace(
    a: &Args,
    swapped: &bundle::Swapped,
    clean_args: &[OsString],
    via: &'static str,
    verify_survival: bool,
    warm_done: Option<&WarmDone>,
    timing: &mut Timing,
) -> bool {
    ls_fallback::drain_launch_services(a.wait, &a.dest);
    timing.mark("helper.asn_cleared");
    let ls_status = ls_fallback::ls_register_bundle(&a.dest);
    timing.mark("helper.ls_registered");
    if ls_status != 0 {
        timing.log(&format!("LSRegisterURL returned OSStatus {ls_status}"));
    }
    let log = |m: &str| timing.log(m);
    match ls_fallback::open_bundle_retrying(&a.dest, clean_args, !a.no_activate, a.wait, &log) {
        Ok(new_pid) => {
            timing.mark("helper.open_returned");
            if verify_survival {
                if let Err(why) = verify_pid_survives(new_pid, FALLBACK_SURVIVAL_WINDOW) {
                    timing.log(&format!(
                        "NSWorkspace fallback pid {new_pid} failed startup check ({why}); rolling back to previous bundle"
                    ));
                    rollback_and_reopen(a, swapped, clean_args, &why, warm_done, timing);
                    return false;
                }
                timing.mark("helper.fallback_verified");
            }
            timing.launched_via = Some(via);
            timing.log(&format!("NSWorkspace launched {} (pid {new_pid})", a.dest.display()));
            timing.collect_warm(warm_done);
            timing.flush_json(true, None);
            true
        }
        Err(e) => {
            timing.log(&format!("NSWorkspace launch failed ({e}); rolling back to previous bundle"));
            rollback_and_reopen(a, swapped, clean_args, &e, warm_done, timing);
            false
        }
    }
}

/// Verifies an `NSWorkspace`-launched replacement process survives `window` (or exits cleanly
/// with status 0) via `kqueue(EVFILT_PROC, NOTE_EXIT | NOTE_EXITSTATUS)` before deleting the
/// displaced previous bundle.
fn verify_pid_survives(pid: i32, window: Duration) -> Result<(), String> {
    if pid <= 0 {
        return Err(format!("invalid replacement pid {pid}"));
    }
    let deadline = Instant::now() + window;
    // SAFETY: `kqueue(2)` returns a new file descriptor or -1.
    let kq = unsafe { libc::kqueue() };
    if kq < 0 {
        while Instant::now() < deadline {
            if pid_gone(pid as u32) {
                return Err(format!("pid {pid} exited before survival check completed"));
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        return if pid_gone(pid as u32) {
            Err(format!("pid {pid} exited before survival check completed"))
        } else {
            Ok(())
        };
    }

    let change = libc::kevent {
        ident: pid as libc::uintptr_t,
        filter: libc::EVFILT_PROC,
        flags: libc::EV_ADD | libc::EV_ONESHOT,
        fflags: libc::NOTE_EXIT | libc::NOTE_EXITSTATUS,
        data: 0,
        udata: std::ptr::null_mut(),
    };
    // SAFETY: `kq` is an open kqueue fd and `&change` points to one initialized `kevent`.
    let reg = unsafe { libc::kevent(kq, &change, 1, std::ptr::null_mut(), 0, std::ptr::null()) };
    if reg < 0 {
        let err = io::Error::last_os_error();
        // SAFETY: `kq` is an open file descriptor owned by this function.
        unsafe { libc::close(kq) };
        if err.raw_os_error() == Some(libc::ESRCH) {
            return Err(format!("pid {pid} exited immediately after launch"));
        }
        return Err(format!("could not monitor replacement pid {pid}: {err}"));
    }

    let outcome = loop {
        let rem = deadline.saturating_duration_since(Instant::now());
        if rem.is_zero() {
            break if pid_gone(pid as u32) {
                Err(format!("pid {pid} exited without status during startup"))
            } else {
                Ok(())
            };
        }
        let ts = libc::timespec {
            tv_sec: rem.as_secs() as libc::time_t,
            tv_nsec: rem.subsec_nanos() as libc::c_long,
        };
        // SAFETY: zeroed `libc::kevent` is valid as an out-parameter for `kevent(2)`.
        let mut out: libc::kevent = unsafe { std::mem::zeroed() };
        // SAFETY: `kq` is valid; `out` and `ts` are valid pointers for one event with timeout.
        let n = unsafe { libc::kevent(kq, std::ptr::null(), 0, &mut out, 1, &ts) };
        if n > 0 {
            if (out.fflags & libc::NOTE_EXITSTATUS) != 0 {
                let status = out.data as libc::c_int;
                if libc::WIFEXITED(status) && libc::WEXITSTATUS(status) == 0 {
                    break Ok(());
                }
                if libc::WIFSIGNALED(status) {
                    break Err(format!("pid {pid} crashed during startup (signal {})", libc::WTERMSIG(status)));
                }
                if libc::WIFEXITED(status) {
                    break Err(format!("pid {pid} exited during startup (exit code {})", libc::WEXITSTATUS(status)));
                }
                break Err(format!("pid {pid} exited abnormally during startup (status {status})"));
            }
            break Err(format!("pid {pid} exited during startup with unknown status"));
        }
        if n == 0 {
            continue;
        }
        if io::Error::last_os_error().raw_os_error() == Some(libc::EINTR) {
            continue;
        }
        break Err(format!("kqueue survival wait failed: {}", io::Error::last_os_error()));
    };

    // SAFETY: `kq` is an open file descriptor closed once here.
    unsafe { libc::close(kq) };
    outcome
}

fn rollback_and_reopen(
    a: &Args,
    swapped: &bundle::Swapped,
    clean_args: &[OsString],
    reason: &str,
    warm_done: Option<&WarmDone>,
    timing: &mut Timing,
) {
    // Persist the error receipt BEFORE reopening the restored bundle so it reads the failure on boot.
    receipt::record_apply_failure(&a.updates, &a.version, reason);
    if let Err(rb_err) = bundle::rollback_swap(swapped, &a.dest) {
        timing.log(&format!("rollback also failed: {rb_err}"));
    } else {
        ls_fallback::ls_register_bundle(&a.dest);
        let log = |m: &str| timing.log(m);
        if let Err(relaunch_err) =
            ls_fallback::open_bundle_retrying(&a.dest, clean_args, !a.no_activate, a.wait, &log)
        {
            timing.log(&format!("reopening restored bundle after rollback failed: {relaunch_err}"));
        }
    }
    timing.collect_warm(warm_done);
    timing.flush_json(false, Some(reason));
}

fn pid_gone(pid: u32) -> bool {
    // SAFETY: `kill(pid, 0)` only checks process existence without delivering a signal.
    let rc = unsafe { libc::kill(pid as libc::pid_t, 0) };
    rc != 0 && io::Error::last_os_error().raw_os_error() == Some(libc::ESRCH)
}

/// Waits for `pid` to exit using macOS `kqueue` (`EVFILT_PROC` / `NOTE_EXIT`), waking within
/// microseconds of `_exit(0)` with a post-register `kill(pid, 0)` race check and bounded fallback.
fn wait_for_exit(pid: u32, timeout: Duration) -> bool {
    let deadline = Instant::now() + timeout;
    // SAFETY: `kqueue(2)` takes no arguments and returns a new file descriptor or -1.
    let kq = unsafe { libc::kqueue() };
    if kq < 0 {
        return wait_for_exit_poll(pid, deadline);
    }

    let change = libc::kevent {
        ident: pid as libc::uintptr_t,
        filter: libc::EVFILT_PROC,
        flags: libc::EV_ADD | libc::EV_ONESHOT,
        fflags: libc::NOTE_EXIT,
        data: 0,
        udata: std::ptr::null_mut(),
    };
    // SAFETY: `kq` is an open kqueue fd and `&change` points to one initialized `kevent`.
    let reg = unsafe { libc::kevent(kq, &change, 1, std::ptr::null_mut(), 0, std::ptr::null()) };
    if reg < 0 {
        let err = io::Error::last_os_error().raw_os_error();
        // SAFETY: `kq` is an open file descriptor owned by this function.
        unsafe { libc::close(kq) };
        if err == Some(libc::ESRCH) {
            return true;
        }
        return wait_for_exit_poll(pid, deadline);
    }

    if pid_gone(pid) {
        // SAFETY: `kq` is an open file descriptor owned by this function.
        unsafe { libc::close(kq) };
        return true;
    }

    let exited = loop {
        let rem = deadline.saturating_duration_since(Instant::now());
        if rem.is_zero() {
            break pid_gone(pid);
        }
        let ts = libc::timespec {
            tv_sec: rem.as_secs() as libc::time_t,
            tv_nsec: rem.subsec_nanos() as libc::c_long,
        };
        // SAFETY: zeroed `libc::kevent` is valid as an out-parameter for `kevent(2)`.
        let mut out: libc::kevent = unsafe { std::mem::zeroed() };
        // SAFETY: `kq` is valid; `out` and `ts` are valid pointers for one event with timeout.
        let n = unsafe { libc::kevent(kq, std::ptr::null(), 0, &mut out, 1, &ts) };
        if n > 0 {
            break true;
        }
        if n == 0 {
            continue;
        }
        if io::Error::last_os_error().raw_os_error() == Some(libc::EINTR) {
            continue;
        }
        break wait_for_exit_poll(pid, deadline);
    };

    // SAFETY: `kq` is an open file descriptor closed once here.
    unsafe { libc::close(kq) };
    exited
}

fn wait_for_exit_poll(pid: u32, deadline: Instant) -> bool {
    while Instant::now() < deadline {
        if pid_gone(pid) {
            return true;
        }
        std::thread::sleep(Duration::from_millis(2));
    }
    pid_gone(pid)
}