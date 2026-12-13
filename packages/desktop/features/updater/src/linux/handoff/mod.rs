//! Native Linux `opencode-desktop --apply-update …` overlapped update supervisor.
//!
//! Spawned from `/proc/self/exe` (already-mounted ELF in warm page cache -> ~1.2 ms startup,
//! zero double FUSE mount) and intercepted at the top of `run_native()` before storage,
//! `single_instance`, or Wayland/X11 init. Driven by an explicit [`HandoffState`] machine where
//! `wait_w` (`OPENCODE_UPDATE_WAIT_FD` write end) exists strictly in pre-`'G'` states:
//!
//! - **Relaunch (`--relaunch`):**
//!   1. Prewarms the staged AppImage head (`32 MiB`) + profile SQLite/WAL/handoff/`launch-pages.bin`
//!      via `POSIX_FADV_WILLNEED` and atomically exchanges `ready_dir/<payload>` with `dest` via
//!      `renameat2(RENAME_EXCHANGE)` (or zero-window `linkat`+`renameat` / copy-backup+`renameat`
//!      fallback) while the old window stays live.
//!   2. Directly spawns `dest` (zero `/bin/sh`) with `OPENCODE_UPDATE_READY_FD=3`,
//!      `OPENCODE_UPDATE_WAIT_FD=4`, `OPENCODE_UPDATE_WARMED=1`, scrubbed env, and pre-`'M'`
//!      `stderr` capture.
//!   3. Waits for `'M'` (`8 s` FUSE / `15 s` extract-and-run; `23 s` worst case < `30 s` parent
//!      timeout). On any failure before `'M'`, reaps the child process group, reverses the swap
//!      with zero blackout, clears stale `staged-linux.json` + `ready_dir`, writes `'E' + reason`
//!      to `--ctrl-fd`, and exits `1`.
//!   4. On `'M'`, writes `'M'` to `--ctrl-fd` (checked: if parent closed the pipe, aborts the
//!      parked child, rolls back, cleans receipts, and exits `1`), waits on `pidfd_open(old_pid)`
//!      (`30 s` deadline), sweeps positively-identified stale GUI siblings, and consumes `wait_w`
//!      to write `'G'`.
//!   5. Polls up to `5 s` for Frame 1 (`'R'`). On `'R'`, writes `installed-linux.json`, clears
//!      `staged-linux.json` + `apply-error.json`, removes `ready_dir`, writes `apply-timing.json`,
//!      and exits `0`. On crash/hang before `'R'`, reaps child process group, reverses swap,
//!      clears stale `staged-linux.json` + `ready_dir`, writes `apply-error.json`, and relaunches
//!      the restored previous AppImage.
//! - **Install-on-quit (no `--relaunch`):** waits on `pidfd_open(old_pid)`, performs O(1) swap,
//!   writes `installed-linux.json`, removes `ready_dir`, writes `apply-timing.json`, and exits `0`.

#![allow(unsafe_code)]

use std::ffi::OsString;
use std::fs::OpenOptions;
use std::io::Write as _;
use std::os::fd::{OwnedFd, RawFd};
use std::path::PathBuf;
use std::time::Duration;

use super::detect;
use super::dirfd::{self, VerifiedDir};
use super::receipt::{self, StagedMeta};
use super::unpacked;

pub mod spawn;
mod swap;

pub use self::spawn::spawn_supervisor;

use self::spawn::SpawnedChild;
use self::swap::SwapRecord;

const EXIT_WAIT_TIMEOUT: Duration = Duration::from_secs(30);
const MAIN_TIMEOUT_FUSE: Duration = Duration::from_secs(8);
const MAIN_TIMEOUT_EXTRACT: Duration = Duration::from_secs(15);
const FIRST_FRAME_TIMEOUT: Duration = Duration::from_secs(5);

/// Intercepts `opencode-desktop --apply-update …` before storage/display initialization and exits
/// directly with the supervisor's exit code.
pub fn run_if_asked(data_dir: impl FnOnce() -> Option<PathBuf>) {
    if std::env::args().nth(1).as_deref() == Some("--apply-update") {
        std::process::exit(run(data_dir()));
    }
}

#[derive(Default)]
struct Args {
    wait: u32,
    dest: PathBuf,
    ready_dir: PathBuf,
    staged_name: String,
    parent_dev: u64,
    parent_ino: u64,
    staged_dev: u64,
    staged_ino: u64,
    staged_size: u64,
    staged_ctime: i64,
    version: String,
    sha256: String,
    updates: PathBuf,
    cwd: PathBuf,
    ctrl_fd: RawFd,
    relaunch: bool,
    extract_and_run: bool,
    unpacked: bool,
    bin_name: String,
    rest: Vec<OsString>,
}

fn parse() -> Option<Args> {
    let mut a = Args { ctrl_fd: -1, ..Args::default() };
    let mut it = std::env::args_os().skip(2);
    while let Some(flag_os) = it.next() {
        let flag = flag_os.to_str()?;
        match flag {
            "--wait" => a.wait = it.next()?.to_str()?.parse().ok()?,
            "--dest" => a.dest = it.next()?.into(),
            "--ready-dir" => a.ready_dir = it.next()?.into(),
            "--staged-name" => a.staged_name = it.next()?.to_str()?.to_owned(),
            "--parent-dev" => a.parent_dev = it.next()?.to_str()?.parse().ok()?,
            "--parent-ino" => a.parent_ino = it.next()?.to_str()?.parse().ok()?,
            "--staged-dev" => a.staged_dev = it.next()?.to_str()?.parse().ok()?,
            "--staged-ino" => a.staged_ino = it.next()?.to_str()?.parse().ok()?,
            "--staged-size" => a.staged_size = it.next()?.to_str()?.parse().ok()?,
            "--staged-ctime" => a.staged_ctime = it.next()?.to_str()?.parse().ok()?,
            "--version" => a.version = it.next()?.to_str()?.to_owned(),
            "--sha256" => a.sha256 = it.next()?.to_str()?.to_owned(),
            "--updates" => a.updates = it.next()?.into(),
            "--cwd" => a.cwd = it.next()?.into(),
            "--ctrl-fd" => a.ctrl_fd = it.next()?.to_str()?.parse().ok()?,
            "--relaunch" => a.relaunch = true,
            "--extract-and-run" => a.extract_and_run = true,
            "--unpacked" => a.unpacked = true,
            "--bin-name" => a.bin_name = it.next()?.to_str()?.to_owned(),
            "--" => {
                a.rest = it.collect();
                break;
            }
            _ => return None,
        }
    }
    if a.unpacked && a.bin_name.is_empty() {
        a.bin_name = detect::PACKAGE.to_owned();
    }
    let valid = !a.dest.as_os_str().is_empty()
        && !a.ready_dir.as_os_str().is_empty()
        && !a.staged_name.is_empty()
        && !a.updates.as_os_str().is_empty()
        && a.sha256.len() == 64;
    valid.then_some(a)
}

fn now_realtime_us() -> u64 {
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
    started_mono: rune::time::Instant,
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
            started_mono: rune::time::Instant::now(),
            entered_us: now_realtime_us(),
            swapped_via: None,
            launched_via: None,
            marks: Vec::with_capacity(14),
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

/// Explicit state machine for the Linux `--apply-update` handoff supervisor.
/// Each variant carries strictly the linear resources valid in that phase (`wait_w` exists only in
/// pre-`'G'` states and is consumed when transitioning to `WaitingFirstFrame`).
enum HandoffState {
    Init,
    WaitingQuitOnlyExit,
    WaitingChildMain { swap: SwapRecord, child: SpawnedChild, wait_w: OwnedFd, tried_extract: bool },
    WaitingOldExit { swap: SwapRecord, child: SpawnedChild, wait_w: OwnedFd },
    WaitingFirstFrame { swap: SwapRecord, child: SpawnedChild },
    Done,
    Failed,
}

enum HandoffEvent {
    Start { relaunch: bool },
    QuitOnlyOldExited,
    QuitOnlyOldTimeout,
    QuitOnlySwapped(SwapRecord),
    QuitOnlySwapFailed(String),
    SwappedAndSpawned { swap: SwapRecord, child: SpawnedChild, wait_w: OwnedFd, tried_extract: bool },
    SwapOrSpawnFailed { swap: Option<SwapRecord>, reason: String },
    ChildEnteredMain,
    ChildFailedBeforeMain(String),
    CtrlMainFailed(String),
    OldPidExited,
    OldPidTimeout,
    GoSent,
    SendGoFailed(String),
    ChildFrameReady,
    ChildFailedBeforeFrame(String),
}

enum HandoffEffect {
    WaitOldExitForQuitOnly,
    PerformQuitOnlySwap,
    PrewarmSwapAndSpawn,
    RetrySpawnWithExtract { swap: SwapRecord, failed_child: SpawnedChild, wait_w: OwnedFd, reason: String },
    WaitChildMain { tried_extract: bool },
    NotifyParentMainAndWaitOldExit,
    SweepSiblingsAndSendGo { wait_w: OwnedFd },
    WaitChildFirstFrame,
    FinalizeSuccess { swap: Option<SwapRecord> },
    AbortAndRollbackBeforeMain {
        swap: Option<SwapRecord>,
        child: Option<(SpawnedChild, OwnedFd)>,
        reason: String,
    },
    AbortParkedChildAndRollback {
        swap: SwapRecord,
        child: SpawnedChild,
        wait_w: OwnedFd,
        reason: String,
    },
    RollbackAndRelaunchOld {
        swap: SwapRecord,
        child: SpawnedChild,
        reason: String,
    },
    FailQuitOnly { reason: String, retire_stage: bool },
}

/// Pure transition function: zero I/O, zero sleeps, zero side effects.
fn step(state: &mut HandoffState, event: HandoffEvent) -> HandoffEffect {
    let prev = std::mem::replace(state, HandoffState::Failed);
    match (prev, event) {
        (HandoffState::Init, HandoffEvent::Start { relaunch: false }) => {
            *state = HandoffState::WaitingQuitOnlyExit;
            HandoffEffect::WaitOldExitForQuitOnly
        }
        (HandoffState::Init, HandoffEvent::Start { relaunch: true }) => {
            *state = HandoffState::Init;
            HandoffEffect::PrewarmSwapAndSpawn
        }
        (HandoffState::WaitingQuitOnlyExit, HandoffEvent::QuitOnlyOldExited) => {
            *state = HandoffState::WaitingQuitOnlyExit;
            HandoffEffect::PerformQuitOnlySwap
        }
        (HandoffState::WaitingQuitOnlyExit, HandoffEvent::QuitOnlyOldTimeout) => {
            *state = HandoffState::Failed;
            HandoffEffect::FailQuitOnly {
                reason: format!("previous process did not exit within {}s", EXIT_WAIT_TIMEOUT.as_secs()),
                retire_stage: false,
            }
        }
        (HandoffState::WaitingQuitOnlyExit, HandoffEvent::QuitOnlySwapped(swap)) => {
            *state = HandoffState::Done;
            HandoffEffect::FinalizeSuccess { swap: Some(swap) }
        }
        (HandoffState::WaitingQuitOnlyExit, HandoffEvent::QuitOnlySwapFailed(reason)) => {
            *state = HandoffState::Failed;
            HandoffEffect::FailQuitOnly { reason, retire_stage: true }
        }
        (HandoffState::Init, HandoffEvent::SwappedAndSpawned { swap, child, wait_w, tried_extract }) => {
            *state = HandoffState::WaitingChildMain { swap, child, wait_w, tried_extract };
            HandoffEffect::WaitChildMain { tried_extract }
        }
        (HandoffState::Init, HandoffEvent::SwapOrSpawnFailed { swap, reason }) => {
            *state = HandoffState::Failed;
            HandoffEffect::AbortAndRollbackBeforeMain { swap, child: None, reason }
        }
        (HandoffState::WaitingChildMain { swap, child, wait_w, .. }, HandoffEvent::ChildEnteredMain) => {
            *state = HandoffState::WaitingOldExit { swap, child, wait_w };
            HandoffEffect::NotifyParentMainAndWaitOldExit
        }
        (
            HandoffState::WaitingChildMain { swap, child, wait_w, tried_extract },
            HandoffEvent::ChildFailedBeforeMain(reason),
        ) => {
            if !tried_extract
                && (reason.contains("fusermount") || reason.contains("Cannot mount AppImage"))
            {
                *state = HandoffState::Init;
                HandoffEffect::RetrySpawnWithExtract { swap, failed_child: child, wait_w, reason }
            } else {
                *state = HandoffState::Failed;
                HandoffEffect::AbortAndRollbackBeforeMain {
                    swap: Some(swap),
                    child: Some((child, wait_w)),
                    reason,
                }
            }
        }
        (HandoffState::WaitingOldExit { swap, child, wait_w }, HandoffEvent::OldPidExited) => {
            *state = HandoffState::WaitingFirstFrame { swap, child };
            HandoffEffect::SweepSiblingsAndSendGo { wait_w }
        }
        (HandoffState::WaitingOldExit { swap, child, wait_w }, HandoffEvent::CtrlMainFailed(reason)) => {
            *state = HandoffState::Failed;
            HandoffEffect::AbortParkedChildAndRollback { swap, child, wait_w, reason }
        }
        (HandoffState::WaitingOldExit { swap, child, wait_w }, HandoffEvent::OldPidTimeout) => {
            *state = HandoffState::Failed;
            HandoffEffect::AbortParkedChildAndRollback {
                swap,
                child,
                wait_w,
                reason: format!("previous process did not exit within {}s", EXIT_WAIT_TIMEOUT.as_secs()),
            }
        }
        (HandoffState::WaitingFirstFrame { swap, child }, HandoffEvent::GoSent) => {
            *state = HandoffState::WaitingFirstFrame { swap, child };
            HandoffEffect::WaitChildFirstFrame
        }
        (HandoffState::WaitingFirstFrame { swap, child }, HandoffEvent::SendGoFailed(reason))
        | (HandoffState::WaitingFirstFrame { swap, child }, HandoffEvent::ChildFailedBeforeFrame(reason)) => {
            *state = HandoffState::Failed;
            HandoffEffect::RollbackAndRelaunchOld { swap, child, reason }
        }
        (HandoffState::WaitingFirstFrame { swap, .. }, HandoffEvent::ChildFrameReady) => {
            *state = HandoffState::Done;
            HandoffEffect::FinalizeSuccess { swap: Some(swap) }
        }
        (_, _) => {
            *state = HandoffState::Failed;
            HandoffEffect::FailQuitOnly {
                reason: "unexpected handoff state transition".into(),
                retire_stage: false,
            }
        }
    }
}

/// Verifies that `ready_dir` is strictly a user-owned `0700` non-symlink `ready-*` child inside
/// `updates` (or the verified target-volume `0700` `.opencode-rune.updates-<uid>` root beside
/// `dest`) before any recursive cleanup is allowed.
fn verified_owned_ready_dir(a: &Args) -> bool {
    let uid = dirfd::effective_uid();
    let Some(name) = a.ready_dir.file_name().and_then(|n| n.to_str()) else {
        return false;
    };
    if !name.starts_with("ready-") || name.contains(['/', '\\', '\0']) || name.contains("..") {
        return false;
    }
    let Some(parent) = a.ready_dir.parent() else {
        return false;
    };
    let in_updates = parent == a.updates.as_path();
    let in_target_vol = a
        .dest
        .parent()
        .map(|dp| dp.join(receipt::target_volume_root_name(uid)))
        .as_deref()
        == Some(parent);
    if !in_updates && !in_target_vol {
        return false;
    }
    VerifiedDir::open_private_0700(parent, uid).is_ok()
        && VerifiedDir::open_private_0700(&a.ready_dir, uid).is_ok()
}

/// Clears `staged-linux.json` and deletes `ready_dir` strictly when `ready_dir` passes ownership
/// verification (never blindly deleting an unverified directory on pre-swap verification failures).
fn retire_failed_stage(a: &Args) {
    if !verified_owned_ready_dir(a) {
        return;
    }
    receipt::clear_staged_receipt(&a.updates);
    std::fs::remove_dir_all(&a.ready_dir).ok();
}

fn run(data_dir: Option<PathBuf>) -> i32 {
    let Some(a) = parse() else { return 2 };
    // Ignore SIGPIPE so closed control/wait pipes return EPIPE cleanly instead of terminating.
    // SAFETY: setting `SIGPIPE` disposition to `SIG_IGN` is POSIX-defined and async-signal-safe.
    unsafe { libc::signal(libc::SIGPIPE, libc::SIG_IGN) };

    let mut timing = Timing::new(&a);
    timing.log(&format!(
        "installing {} from {}/{} into {} (wait pid {}, relaunch={}, unpacked={}, extract_and_run={})",
        a.version, a.ready_dir.display(), a.staged_name, a.dest.display(), a.wait, a.relaunch, a.unpacked, a.extract_and_run
    ));

    let old_appdir = std::env::var_os("APPDIR").map(PathBuf::from);
    let clean_args: Vec<OsString> = rune::tooling::without_relaunch_drops(a.rest.clone());
    let expected_parent = (a.parent_dev, a.parent_ino);
    let expected_meta = StagedMeta {
        dev: a.staged_dev,
        ino: a.staged_ino,
        size: a.staged_size,
        ctime_nsec: a.staged_ctime,
    };
    let exec_tmpdir_parent = a.ready_dir.parent().unwrap_or(a.updates.as_path()).to_path_buf();
    let launch_exe = if a.unpacked { a.dest.join("bin").join(&a.bin_name) } else { a.dest.clone() };

    let mut state = HandoffState::Init;
    let mut effect = step(&mut state, HandoffEvent::Start { relaunch: a.relaunch });
    let mut stderr_buf: Vec<u8> = Vec::new();

    loop {
        let next_event = match effect {
            HandoffEffect::WaitOldExitForQuitOnly => {
                if spawn::wait_for_old_exit(a.wait, EXIT_WAIT_TIMEOUT) {
                    timing.mark("helper.old_exited");
                    timing.log(&format!("process {} exited (install-on-quit)", a.wait));
                    HandoffEvent::QuitOnlyOldExited
                } else {
                    HandoffEvent::QuitOnlyOldTimeout
                }
            }
            HandoffEffect::PerformQuitOnlySwap => {
                let swap_res = if a.unpacked {
                    swap::prewarm_and_swap_unpacked(
                        &a.dest, &a.ready_dir, &a.staged_name, &a.bin_name,
                        expected_parent, expected_meta, data_dir.as_deref(), &a.updates, false,
                    )
                } else {
                    swap::prewarm_and_swap(
                        &a.dest, &a.ready_dir, &a.staged_name, expected_parent, expected_meta,
                        &a.sha256, data_dir.as_deref(), &a.updates, false,
                    )
                };
                match swap_res {
                    Ok(swap) => {
                        timing.swapped_via = Some(swap.method);
                        timing.mark("helper.swapped");
                        timing.log(&format!("swapped {} via {}", a.version, swap.method));
                        HandoffEvent::QuitOnlySwapped(swap)
                    }
                    Err(e) => HandoffEvent::QuitOnlySwapFailed(e),
                }
            }
            HandoffEffect::PrewarmSwapAndSpawn => {
                let swap_res = if a.unpacked {
                    swap::prewarm_and_swap_unpacked(
                        &a.dest, &a.ready_dir, &a.staged_name, &a.bin_name,
                        expected_parent, expected_meta, data_dir.as_deref(), &a.updates, true,
                    )
                } else {
                    swap::prewarm_and_swap(
                        &a.dest, &a.ready_dir, &a.staged_name, expected_parent, expected_meta,
                        &a.sha256, data_dir.as_deref(), &a.updates, true,
                    )
                };
                match swap_res {
                    Ok(swap) => {
                        timing.swapped_via = Some(swap.method);
                        timing.mark("helper.swapped");
                        timing.log(&format!("prewarmed + swapped {} via {}", a.version, swap.method));
                        match spawn::spawn_child_overlapped(
                            &launch_exe, &clean_args, a.wait, &a.cwd, old_appdir.as_deref(),
                            !a.unpacked && a.extract_and_run, &exec_tmpdir_parent,
                        ) {
                            Ok((child, wait_w)) => {
                                timing.mark("helper.spawned");
                                timing.log(&format!("spawned replacement pid {}", child.child.id()));
                                HandoffEvent::SwappedAndSpawned {
                                    swap,
                                    child,
                                    wait_w,
                                    tried_extract: a.unpacked || a.extract_and_run,
                                }
                            }
                            Err(reason) => HandoffEvent::SwapOrSpawnFailed { swap: Some(swap), reason },
                        }
                    }
                    Err(reason) => HandoffEvent::SwapOrSpawnFailed { swap: None, reason },
                }
            }
            HandoffEffect::RetrySpawnWithExtract { swap, mut failed_child, wait_w, reason } => {
                timing.log(&format!("FUSE pre-'M' launch failed ({reason}); retrying with APPIMAGE_EXTRACT_AND_RUN=1"));
                drop(wait_w);
                spawn::reap_or_kill_child(&mut failed_child.child, "fuse pre-'M' retry");
                stderr_buf.clear();
                match spawn::spawn_child_overlapped(
                    &a.dest, &clean_args, a.wait, &a.cwd, old_appdir.as_deref(),
                    true, &exec_tmpdir_parent,
                ) {
                    Ok((child, wait_w)) => {
                        timing.mark("helper.spawned_extract_retry");
                        timing.log(&format!("re-spawned replacement pid {} (extract-and-run)", child.child.id()));
                        HandoffEvent::SwappedAndSpawned { swap, child, wait_w, tried_extract: true }
                    }
                    Err(reason) => HandoffEvent::SwapOrSpawnFailed { swap: Some(swap), reason },
                }
            }
            HandoffEffect::WaitChildMain { tried_extract } => {
                let HandoffState::WaitingChildMain { child, .. } = &mut state else { return 1 };
                let timeout = if tried_extract { MAIN_TIMEOUT_EXTRACT } else { MAIN_TIMEOUT_FUSE };
                match spawn::wait_for_ready_byte(child, b'M', timeout, Some(a.ctrl_fd), &mut stderr_buf) {
                    Ok(()) => {
                        timing.mark("helper.ready_main");
                        timing.log("replacement entered main ('M') and parked on wait gate");
                        HandoffEvent::ChildEnteredMain
                    }
                    Err(reason) => HandoffEvent::ChildFailedBeforeMain(reason),
                }
            }
            HandoffEffect::NotifyParentMainAndWaitOldExit => {
                if let Err(reason) = spawn::write_ctrl_main(a.ctrl_fd) {
                    timing.log(&format!("failed sending 'M' to parent ({reason}); aborting handover"));
                    HandoffEvent::CtrlMainFailed(reason)
                } else {
                    timing.mark("helper.ctrl_main_sent");
                    if spawn::wait_for_old_exit(a.wait, EXIT_WAIT_TIMEOUT) {
                        timing.mark("helper.old_exited");
                        timing.log(&format!("process {} exited", a.wait));
                        HandoffEvent::OldPidExited
                    } else {
                        HandoffEvent::OldPidTimeout
                    }
                }
            }
            HandoffEffect::SweepSiblingsAndSendGo { wait_w } => {
                let HandoffState::WaitingFirstFrame { swap, child } = &mut state else { return 1 };
                let displaced = a.unpacked.then(|| swap.displaced_exe_path(&a.bin_name)).flatten();
                let killed = spawn::sweep_stale_siblings(a.wait, child.child.id(), &a.dest, displaced.as_deref());
                if killed > 0 {
                    timing.log(&format!("terminated {killed} stale GUI sibling(s)"));
                }
                match spawn::send_go(wait_w) {
                    Ok(()) => {
                        timing.mark("helper.go_sent");
                        timing.log("sent 'G' wake token to parked replacement");
                        HandoffEvent::GoSent
                    }
                    Err(reason) => HandoffEvent::SendGoFailed(reason),
                }
            }
            HandoffEffect::WaitChildFirstFrame => {
                let HandoffState::WaitingFirstFrame { child, .. } = &mut state else { return 1 };
                match spawn::wait_for_ready_byte(child, b'R', FIRST_FRAME_TIMEOUT, None, &mut stderr_buf) {
                    Ok(()) => {
                        timing.launched_via = Some("direct_overlapped");
                        timing.mark("helper.ready_frame");
                        timing.log("replacement presented Frame 1 ('R')");
                        HandoffEvent::ChildFrameReady
                    }
                    Err(reason) => HandoffEvent::ChildFailedBeforeFrame(reason),
                }
            }
            HandoffEffect::FinalizeSuccess { swap } => {
                receipt::write_installed_receipt(&a.updates, &launch_exe, &a.version, &a.sha256);
                receipt::clear_staged_receipt(&a.updates);
                receipt::clear_apply_failure(&a.updates);
                if let Some(swap) = swap {
                    swap.retire_sibling_backup();
                    drop(swap);
                }
                std::fs::remove_dir_all(&a.ready_dir).ok();
                if a.unpacked {
                    unpacked::refresh_xdg_if_registered(&a.dest);
                }
                timing.mark("helper.finalized");
                timing.flush_json(true, None);
                return 0;
            }
            HandoffEffect::AbortAndRollbackBeforeMain { swap, child, mut reason } => {
                timing.log(&format!("pre-'M' failure ({reason}); rolling back with zero blackout"));
                if let Some((mut c, wait_w)) = child {
                    drop(wait_w);
                    spawn::reap_or_kill_child(&mut c.child, "pre-'M' abort");
                }
                let safe_to_retire = match swap {
                    Some(swap) => match swap.rollback() {
                        Ok(()) => {
                            timing.mark("helper.rolled_back");
                            timing.log("atomic rollback complete; previous build untouched");
                            true
                        }
                        Err(rb_err) => {
                            timing.log(&format!("rollback failed: {rb_err}"));
                            reason = format!("{reason}; rollback failed: {rb_err}");
                            false
                        }
                    },
                    None => verified_owned_ready_dir(&a),
                };
                if safe_to_retire {
                    retire_failed_stage(&a);
                }
                receipt::record_apply_failure(&a.updates, &a.version, &reason);
                spawn::write_ctrl_error(a.ctrl_fd, &reason);
                timing.flush_json(false, Some(&reason));
                return 1;
            }
            HandoffEffect::AbortParkedChildAndRollback { swap, mut child, wait_w, mut reason } => {
                timing.log(&format!("handover aborted ({reason}); stopping parked child & rolling back"));
                spawn::abort_parked_child(&mut child, wait_w);
                match swap.rollback() {
                    Ok(()) => {
                        timing.mark("helper.rolled_back");
                        retire_failed_stage(&a);
                    }
                    Err(rb_err) => {
                        timing.log(&format!("rollback failed: {rb_err}"));
                        reason = format!("{reason}; rollback failed: {rb_err}");
                    }
                }
                receipt::record_apply_failure(&a.updates, &a.version, &reason);
                timing.flush_json(false, Some(&reason));
                return 1;
            }
            HandoffEffect::RollbackAndRelaunchOld { swap, mut child, mut reason } => {
                timing.log(&format!("post-'G'/pre-'R' failure ({reason}); rolling back & relaunching previous build"));
                spawn::reap_or_kill_child(&mut child.child, "pre-'R' abort");
                match swap.rollback() {
                    Ok(()) => {
                        timing.mark("helper.rolled_back");
                        retire_failed_stage(&a);
                        match spawn::spawn_restored_detached(
                            &launch_exe, &clean_args, &a.cwd, old_appdir.as_deref(),
                            !a.unpacked && a.extract_and_run, &exec_tmpdir_parent,
                        ) {
                            Ok(pid) => timing.log(&format!("relaunched restored previous build (pid {pid})")),
                            Err(e) => {
                                timing.log(&format!("failed to relaunch restored build: {e}"));
                                reason = format!("{reason}; relaunch failed: {e}");
                            }
                        }
                    }
                    Err(rb_err) => {
                        timing.log(&format!("rollback failed: {rb_err}"));
                        reason = format!("{reason}; rollback failed: {rb_err}");
                    }
                }
                receipt::record_apply_failure(&a.updates, &a.version, &reason);
                timing.flush_json(false, Some(&reason));
                return 1;
            }
            HandoffEffect::FailQuitOnly { reason, retire_stage } => {
                timing.log(&format!("install-on-quit failed: {reason}"));
                if retire_stage {
                    retire_failed_stage(&a);
                }
                receipt::record_apply_failure(&a.updates, &a.version, &reason);
                timing.flush_json(false, Some(&reason));
                return 1;
            }
        };
        effect = step(&mut state, next_event);
    }
}