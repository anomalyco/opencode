//! `Power`: keeps the display awake while any plugin holds a lock (Desktop's
//! `powerSaveBlocker.start("prevent-display-sleep")`). One blocker serves the whole process:
//! - Windows: `SetThreadExecutionState` on the UI thread (every window runs there).
//! - macOS: supervised `caffeinate -d -w <pid>`.
//! - Linux: session D-Bus desktop/portal inhibitors (`org.gnome.SessionManager`,
//!   `org.freedesktop.ScreenSaver`, `org.freedesktop.portal.Inhibit`) with `org.freedesktop.login1`
//!   and `systemd-inhibit` fallbacks on a background worker thread so GNOME/Wayland, KDE, Flatpak,
//!   and headless environments all keep the display awake without blocking the UI thread.
//!
//! A lock goes with the plugin half that took it.
// Only Windows' `SetThreadExecutionState` FFI uses `unsafe`; Linux and macOS stay safe Rust.
#![cfg_attr(target_os = "windows", allow(unsafe_code))]

#[cfg(target_os = "linux")]
mod linux;

use std::cell::RefCell;
use std::collections::BTreeSet;
use std::sync::atomic::{AtomicU64, Ordering};

use rune_psychoscript::JsResult;
use rune_psychoscript::bridge::{HostCtx, Val};

use crate::js::{arg_opt_str, method};

const DEFAULT_REASON: &str = "Keep screen active";

/// The display blocker: released, or held by a set of locks.
#[derive(Debug, PartialEq, Eq)]
enum Blocker {
    Released,
    Held { locks: BTreeSet<u64> },
}

enum Event {
    Acquire { id: u64, reason: String },
    Release(u64),
}

#[derive(Debug, PartialEq, Eq)]
enum Effect {
    Hold(String),
    Let,
}

impl Blocker {
    fn step(self, event: Event) -> (Blocker, Option<Effect>) {
        match (self, event) {
            (Blocker::Released, Event::Acquire { id, reason }) => {
                (Blocker::Held { locks: BTreeSet::from([id]) }, Some(Effect::Hold(reason)))
            }
            (Blocker::Held { mut locks }, Event::Acquire { id, .. }) => {
                locks.insert(id);
                (Blocker::Held { locks }, None)
            }
            (Blocker::Held { mut locks }, Event::Release(id)) => {
                locks.remove(&id);
                if locks.is_empty() {
                    (Blocker::Released, Some(Effect::Let))
                } else {
                    (Blocker::Held { locks }, None)
                }
            }
            (Blocker::Released, Event::Release(_)) => (Blocker::Released, None),
        }
    }
}

thread_local! {
    static BLOCKER: RefCell<Blocker> = const { RefCell::new(Blocker::Released) };
    #[cfg(all(unix, not(target_os = "linux")))]
    static INHIBITOR: RefCell<Option<crate::process::Control>> = const { RefCell::new(None) };
}

static NEXT: AtomicU64 = AtomicU64::new(1);

fn normalize_reason(reason: Option<&str>) -> String {
    match reason.map(str::trim).filter(|r| !r.is_empty()) {
        Some(r) => r.to_owned(),
        None => DEFAULT_REASON.to_owned(),
    }
}

fn dispatch(event: Event) {
    let effect = BLOCKER.with_borrow_mut(|b| {
        let (next, effect) = std::mem::replace(b, Blocker::Released).step(event);
        *b = next;
        effect
    });
    match effect {
        Some(Effect::Hold(reason)) => platform::hold(true, &reason),
        Some(Effect::Let) => platform::hold(false, ""),
        None => {}
    }
}

/// Acquires a display-sleep lock with the default reason and returns its id.
/// Pass the id to [`release`] when done.
pub fn acquire() -> u64 {
    acquire_with_reason(None)
}

/// Acquires a display-sleep lock with an optional human-readable `reason` and returns its id.
/// Pass the id to [`release`] when done.
pub fn acquire_with_reason(reason: Option<&str>) -> u64 {
    let id = NEXT.fetch_add(1, Ordering::Relaxed);
    dispatch(Event::Acquire { id, reason: normalize_reason(reason) });
    id
}

/// Lets lock `id` go (released, or its half went away).
pub fn release(id: u64) {
    dispatch(Event::Release(id));
}

/// Whether at least one display-sleep lock is currently held on this thread.
pub fn is_held() -> bool {
    BLOCKER.with_borrow(|b| matches!(b, Blocker::Held { .. }))
}

/// Populates the JS `Power` service object (`Power.KeepAwake(reason?)`).
/// `on_acquire(id)` lets the host record ownership for reaping when the plugin half stops;
/// `on_release(id)` fires after [`release`] when JS explicitly calls `lock.Release()`.
pub fn build(
    ctx: &mut HostCtx<'_>,
    obj: Val,
    on_acquire: impl Fn(u64) + 'static,
    on_release: impl Fn(u64) + Clone + 'static,
) -> JsResult<()> {
    method(ctx, obj, "KeepAwake", move |ctx, args| {
        let reason = arg_opt_str(ctx, args, 0)?;
        let id = acquire_with_reason(reason.as_deref());
        on_acquire(id);
        let lock = ctx.new_object(1);
        let on_release = on_release.clone();
        method(ctx, lock, "Release", move |_, _| {
            release(id);
            on_release(id);
            Ok(Val::UNDEFINED)
        });
        Ok(lock)
    });
    Ok(())
}

#[cfg(target_os = "windows")]
mod platform {
    use windows_sys::Win32::System::Power::{
        ES_CONTINUOUS, ES_DISPLAY_REQUIRED, SetThreadExecutionState,
    };

    /// The UI thread holds it; every window runs there.
    pub fn hold(on: bool, _reason: &str) {
        // SAFETY: plain flags in, the previous state out.
        unsafe {
            SetThreadExecutionState(if on {
                ES_CONTINUOUS | ES_DISPLAY_REQUIRED
            } else {
                ES_CONTINUOUS
            })
        };
    }
}

#[cfg(target_os = "linux")]
mod platform {
    pub fn hold(on: bool, reason: &str) {
        super::linux::hold(on, reason);
    }
}

#[cfg(all(unix, not(target_os = "linux")))]
mod platform {
    use crate::process::{Spec, launch};

    /// `caffeinate -d` (macOS) or `systemd-inhibit` (other non-Linux Unix), for as long as it's held.
    pub fn hold(on: bool, reason: &str) {
        super::INHIBITOR.with_borrow_mut(|held| {
            if let Some(p) = held.take() {
                p.kill();
            }
            if !on {
                return;
            }
            let (program, args): (&str, Vec<String>) = if cfg!(target_os = "macos") {
                (
                    "caffeinate",
                    vec!["-d".into(), "-w".into(), std::process::id().to_string()],
                )
            } else {
                (
                    "systemd-inhibit",
                    vec![
                        "--what=idle".into(),
                        "--who=OpenCode".into(),
                        format!("--why={reason}"),
                        "sleep".into(),
                        "infinity".into(),
                    ],
                )
            };
            let spec = Spec {
                program: program.into(),
                args,
                env: Vec::new(),
                cwd: String::new(),
                stdin: Vec::new(),
                keep_stdin: false,
                timeout: None,
                encoding: None,
                stderr_file: false,
                detached: false,
                capture_output: false,
            };
            *held = Some(launch(spec, |_| {}));
        });
    }
}

#[cfg(not(any(target_os = "windows", unix)))]
mod platform {
    pub fn hold(_on: bool, _reason: &str) {}
}
