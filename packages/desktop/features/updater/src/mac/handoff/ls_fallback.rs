//! AppKit / Launch Services helpers for macOS update handoff:
//!
//! - `current_app_is_active`: focus probe used before handoff.
//! - `drain_prev_pid_asn`: fast `NSRunningApplication` check invoked by the replacement app right
//!   before `EventLoop` start so pinned "Keep in Dock" tiles attach cleanly with zero duplicate
//!   Dock icon.
//! - `ls_register_bundle`: off-critical-path `LSRegisterURL` refresh (so Finder/Spotlight reflect
//!   the new bundle version without adding Launch Services latency to direct relaunch).
//! - `drain_launch_services` + `open_bundle_retrying`: `NSWorkspace` fallback and rollback path
//!   used when direct `posix_spawn` is declined or when `OPENCODE_RUNE_UPDATE_LAUNCH=nsworkspace`
//!   is explicitly selected.

#![allow(unsafe_code)]

use std::ffi::{OsString, c_void};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, mpsc};
use std::time::{Duration, Instant};

use objc2::rc::{Retained, autoreleasepool};
use objc2::runtime::Bool;
use objc2::{class, msg_send};
use objc2_app_kit::{NSRunningApplication, NSWorkspace, NSWorkspaceOpenConfiguration};
use objc2_foundation::{NSArray, NSError, NSString, NSURL};

const ASN_DRAIN_TIMEOUT: Duration = Duration::from_millis(500);
const PREV_PID_DRAIN_TIMEOUT: Duration = Duration::from_millis(250);
const ASN_DRAIN_POLL: Duration = Duration::from_millis(2);
const OPEN_TIMEOUT: Duration = Duration::from_secs(10);
const OPEN_RETRY_DELAYS_MS: [u64; 4] = [40, 80, 120, 150];

#[link(name = "CoreServices", kind = "framework")]
unsafe extern "C" {
    fn LSRegisterURL(in_url: *const c_void, in_update: u8) -> i32;
}

#[link(name = "CoreFoundation", kind = "framework")]
unsafe extern "C" {
    static kCFRunLoopDefaultMode: *const c_void;
    fn CFRunLoopGetCurrent() -> *mut c_void;
    fn CFRunLoopRunInMode(mode: *const c_void, seconds: f64, return_after_source_handled: u8) -> i32;
    fn CFRunLoopWakeUp(rl: *mut c_void);
    fn CFRetain(cf: *const c_void) -> *const c_void;
    fn CFRelease(cf: *const c_void);
}

/// Whether the running app currently holds OS focus (thread-safe via `NSRunningApplication`).
pub(in crate::mac) fn current_app_is_active() -> bool {
    autoreleasepool(|_| NSRunningApplication::currentApplication().isActive())
}

/// Waits briefly for Launch Services to retire `prev_pid`'s ASN before AppKit registers the
/// replacement process. On direct `posix_spawn` launches `dyld` + pre-loop init already exceed
/// `lsd`'s 2–6 ms reap window, so the first check sees `nil` and returns in ~0.05 ms without
/// initializing `NSWorkspace.runningApplications`.
pub fn drain_prev_pid_asn(prev_pid: u32) {
    if prev_pid == 0 || prev_pid == std::process::id() {
        return;
    }
    let deadline = Instant::now() + PREV_PID_DRAIN_TIMEOUT;
    loop {
        let still_registered = autoreleasepool(|_| {
            // SAFETY: `runningApplicationWithProcessIdentifier:` returns nil or a live
            // `NSRunningApplication` for `prev_pid`.
            let app: Option<Retained<NSRunningApplication>> = unsafe {
                msg_send![
                    class!(NSRunningApplication),
                    runningApplicationWithProcessIdentifier: prev_pid as i32
                ]
            };
            app.is_some()
        });
        if !still_registered {
            return;
        }
        let rem = deadline.saturating_duration_since(Instant::now());
        if rem.is_zero() {
            return;
        }
        let step = rem.as_secs_f64().min(ASN_DRAIN_POLL.as_secs_f64());
        // SAFETY: advances the main run loop in default mode for up to 2 ms so Launch Services
        // notifications can retire `prev_pid`'s ASN entry.
        unsafe { CFRunLoopRunInMode(kCFRunLoopDefaultMode, step, 1) };
    }
}

pub(super) fn normalize_bundle_path(path: &Path) -> PathBuf {
    std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf())
}

/// Drains residual Launch Services ASN entries for `wait_pid` and any stale sibling registered at
/// the same bundle URL (`Hold::Memory`), using `NSRunningApplication` / `NSWorkspace` in-process
/// with 2 ms polling bounded to 500 ms (zero `lsappinfo` subprocesses, zero fixed sleeps).
pub(super) fn drain_launch_services(wait_pid: u32, dest: &Path) {
    let target = normalize_bundle_path(dest);
    let self_pid = std::process::id() as i32;
    let deadline = Instant::now() + ASN_DRAIN_TIMEOUT;
    let mut signalled = false;

    loop {
        let (wait_still_registered, siblings) = autoreleasepool(|_| {
            // SAFETY: `runningApplicationWithProcessIdentifier:` returns nil or a live
            // `NSRunningApplication` for `wait_pid`.
            let wait_app: Option<Retained<NSRunningApplication>> = if wait_pid != 0 {
                unsafe {
                    msg_send![
                        class!(NSRunningApplication),
                        runningApplicationWithProcessIdentifier: wait_pid as i32
                    ]
                }
            } else {
                None
            };
            let workspace = NSWorkspace::sharedWorkspace();
            // SAFETY: `runningApplications` returns a live `NSArray<NSRunningApplication>`.
            let apps: Retained<NSArray<NSRunningApplication>> =
                unsafe { msg_send![&*workspace, runningApplications] };
            let mut matching_pids = Vec::new();
            for app in apps.iter() {
                // SAFETY: standard `NSRunningApplication` accessors.
                let spid: i32 = unsafe { msg_send![&*app, processIdentifier] };
                if spid <= 0 || spid == self_pid || spid == wait_pid as i32 {
                    continue;
                }
                // SAFETY: `bundleURL` returns nil or a live `NSURL`.
                let url: Option<Retained<NSURL>> = unsafe { msg_send![&*app, bundleURL] };
                let Some(url) = url else { continue };
                // SAFETY: `path` returns nil or a live `NSString`.
                let path: Option<Retained<NSString>> = unsafe { msg_send![&*url, path] };
                let Some(path) = path else { continue };
                if normalize_bundle_path(Path::new(&path.to_string())) == target {
                    matching_pids.push(spid);
                }
            }
            (wait_app.is_some(), matching_pids)
        });

        if !wait_still_registered && siblings.is_empty() {
            return;
        }
        if !signalled && !siblings.is_empty() {
            for spid in siblings {
                // SAFETY: terminating a stale sibling process owned by this user at the swapped bundle path.
                unsafe { libc::kill(spid, libc::SIGTERM) };
            }
            signalled = true;
        }
        let rem = deadline.saturating_duration_since(Instant::now());
        if rem.is_zero() {
            return;
        }
        let step = rem.as_secs_f64().min(ASN_DRAIN_POLL.as_secs_f64());
        // SAFETY: advances the main run loop in default mode for up to 2 ms so `NSWorkspace`
        // refreshes its `runningApplications` snapshot as Launch Services notifications arrive.
        unsafe { CFRunLoopRunInMode(kCFRunLoopDefaultMode, step, 1) };
    }
}

pub(super) fn ls_register_bundle(dest: &Path) -> i32 {
    let Some(path_str) = dest.to_str() else { return -50 };
    autoreleasepool(|_| {
        let url = NSURL::fileURLWithPath_isDirectory(&NSString::from_str(path_str), true);
        // SAFETY: `NSURL` is toll-free bridged to `CFURLRef` (`in_update = 1` forces Launch
        // Services to re-index the swapped bundle immediately).
        unsafe { LSRegisterURL(std::ptr::from_ref(&*url).cast::<c_void>(), 1) }
    })
}

struct WakeRunLoop(*mut c_void);
// SAFETY: `CFRunLoopRef` is reference-counted and `CFRunLoopWakeUp`/`CFRelease` are thread-safe.
unsafe impl Send for WakeRunLoop {}
// SAFETY: `CFRunLoopWakeUp` is documented thread-safe by Apple.
unsafe impl Sync for WakeRunLoop {}

impl WakeRunLoop {
    fn current() -> Self {
        // SAFETY: `CFRunLoopGetCurrent` returns the thread's non-null run loop; `CFRetain`
        // balances `CFRelease` in `Drop`.
        let rl = unsafe {
            let cur = CFRunLoopGetCurrent();
            CFRetain(cur.cast_const());
            cur
        };
        Self(rl)
    }

    fn wake(&self) {
        // SAFETY: `self.0` is a retained live `CFRunLoopRef`.
        unsafe { CFRunLoopWakeUp(self.0) };
    }
}

impl Drop for WakeRunLoop {
    fn drop(&mut self) {
        // SAFETY: balances the `CFRetain` in `WakeRunLoop::current`.
        unsafe { CFRelease(self.0.cast_const()) };
    }
}

enum OpenError {
    WrongBundle { pid: i32, actual_path: PathBuf },
    Failed(String),
}

impl OpenError {
    fn into_message(self) -> String {
        match self {
            Self::WrongBundle { pid, actual_path } => format!(
                "Launch Services activated wrong bundle at {} (pid {pid})",
                actual_path.display()
            ),
            Self::Failed(msg) => msg,
        }
    }
}

pub(super) fn open_bundle_retrying(
    dest: &Path,
    args: &[OsString],
    activate: bool,
    wait_pid: u32,
    log: &dyn Fn(&str),
) -> Result<i32, String> {
    let mut create_new = false;
    let attempt = |create_new: &mut bool| -> Result<i32, OpenError> {
        match open_bundle_once(dest, args, activate, *create_new, wait_pid) {
            Ok(pid) => Ok(pid),
            Err(OpenError::WrongBundle { pid, actual_path }) if !*create_new => {
                log(&format!(
                    "NSWorkspace activated wrong bundle {} (pid {pid}) instead of {}; retrying with createsNewApplicationInstance=YES",
                    actual_path.display(),
                    dest.display(),
                ));
                *create_new = true;
                open_bundle_once(dest, args, activate, true, wait_pid)
            }
            Err(e) => Err(e),
        }
    };

    let mut last_err = match attempt(&mut create_new) {
        Ok(pid) => return Ok(pid),
        Err(e) => e,
    };
    for delay_ms in OPEN_RETRY_DELAYS_MS {
        std::thread::sleep(Duration::from_millis(delay_ms));
        ls_register_bundle(dest);
        match attempt(&mut create_new) {
            Ok(pid) => return Ok(pid),
            Err(e) => last_err = e,
        }
    }
    Err(last_err.into_message())
}

fn open_bundle_once(
    dest: &Path,
    args: &[OsString],
    activate: bool,
    create_new: bool,
    wait_pid: u32,
) -> Result<i32, OpenError> {
    let path_str = dest
        .to_str()
        .ok_or_else(|| OpenError::Failed("bundle path is not valid UTF-8".to_owned()))?;
    let expected_target = normalize_bundle_path(dest);
    let self_pid = std::process::id() as i32;
    let (tx, rx) = mpsc::sync_channel::<Result<i32, OpenError>>(1);
    let reply = Arc::new(Mutex::new(Some(tx)));
    let wake_rl = Arc::new(WakeRunLoop::current());

    autoreleasepool(|_| {
        let url = NSURL::fileURLWithPath_isDirectory(&NSString::from_str(path_str), true);
        let workspace = NSWorkspace::sharedWorkspace();
        let config = NSWorkspaceOpenConfiguration::configuration();
        // SAFETY: standard macOS 10.15+ `NSWorkspaceOpenConfiguration` property setters.
        unsafe {
            let _: () = msg_send![&*config, setCreatesNewApplicationInstance: Bool::new(create_new)];
            let _: () = msg_send![&*config, setActivates: Bool::new(activate)];
        }
        if !args.is_empty() {
            let ns_args: Vec<Retained<NSString>> = args
                .iter()
                .map(|a| NSString::from_str(&a.to_string_lossy()))
                .collect();
            let array = NSArray::from_retained_slice(&ns_args);
            // SAFETY: `setArguments:` copies the `NSArray<NSString *>`.
            unsafe {
                let _: () = msg_send![&*config, setArguments: &*array];
            }
        }
        let done_reply = reply.clone();
        let done_rl = wake_rl.clone();
        let done = block2::RcBlock::new(move |app: *mut NSRunningApplication, error: *mut NSError| {
            let outcome = autoreleasepool(|_| {
                // SAFETY: AppKit passes null or live `NSRunningApplication`/`NSError` pointers
                // for the duration of this completion callback.
                if let Some(err) = unsafe { error.as_ref() } {
                    Err(OpenError::Failed(err.localizedDescription().to_string()))
                } else if let Some(running) = unsafe { app.as_ref() } {
                    // SAFETY: `processIdentifier` is a plain `pid_t` getter on a live object.
                    let pid: i32 = unsafe { msg_send![running, processIdentifier] };
                    if pid <= 0 {
                        Err(OpenError::Failed(
                            "Launch Services returned an application with no valid PID".to_owned(),
                        ))
                    } else if pid == self_pid || (wait_pid != 0 && pid == wait_pid as i32) {
                        Err(OpenError::Failed(format!(
                            "Launch Services returned stale/self PID {pid}"
                        )))
                    } else {
                        // SAFETY: `bundleURL` returns nil or a live `NSURL`.
                        let url: Option<Retained<NSURL>> = unsafe { msg_send![running, bundleURL] };
                        let actual_path = url.and_then(|u| {
                            // SAFETY: `path` returns nil or a live `NSString`.
                            let path: Option<Retained<NSString>> = unsafe { msg_send![&*u, path] };
                            path.map(|p| normalize_bundle_path(Path::new(&p.to_string())))
                        });
                        match actual_path {
                            Some(actual_path) if actual_path == expected_target => Ok(pid),
                            Some(actual_path) => Err(OpenError::WrongBundle { pid, actual_path }),
                            None => Err(OpenError::Failed(format!(
                                "Launch Services returned pid {pid} with no bundle URL"
                            ))),
                        }
                    }
                } else {
                    Err(OpenError::Failed(
                        "Launch Services returned neither an application nor an error".to_owned(),
                    ))
                }
            });
            if let Ok(mut slot) = done_reply.lock()
                && let Some(sender) = slot.take()
            {
                sender.send(outcome).ok();
            }
            done_rl.wake();
        });
        // SAFETY: `openApplicationAtURL:configuration:completionHandler:` copies `done` and invokes
        // it once Launch Services completes or fails the launch.
        unsafe {
            let _: () = msg_send![
                &*workspace,
                openApplicationAtURL: &*url,
                configuration: &*config,
                completionHandler: &*done
            ];
        }
    });

    let deadline = Instant::now() + OPEN_TIMEOUT;
    loop {
        match rx.try_recv() {
            Ok(outcome) => return outcome,
            Err(mpsc::TryRecvError::Disconnected) => {
                return Err(OpenError::Failed(
                    "Launch Services callback dropped without result".to_owned(),
                ));
            }
            Err(mpsc::TryRecvError::Empty) => {}
        }
        let rem = deadline.saturating_duration_since(Instant::now());
        if rem.is_zero() {
            return Err(OpenError::Failed(
                "timed out waiting for NSWorkspace openApplicationAtURL".to_owned(),
            ));
        }
        let step = rem.as_secs_f64().min(0.05);
        // SAFETY: runs the current thread's run loop in default mode for up to 50 ms so callbacks
        // dispatched to either XPC background queues (via `CFRunLoopWakeUp`) or the main run loop
        // complete promptly without spinning.
        unsafe { CFRunLoopRunInMode(kCFRunLoopDefaultMode, step, 1) };
    }
}