//! `Power`: keeps the display awake while any plugin holds a lock (Desktop's
//! `powerSaveBlocker.start("prevent-display-sleep")`), backed by upstream
//! [`rune::KeepAwakeGuard`] (`KeepAwakeGuard::display`):
//! - Windows: `SetThreadExecutionState(ES_CONTINUOUS | ES_DISPLAY_REQUIRED | ES_SYSTEM_REQUIRED)`
//!   on Rune's shared process-wide worker thread.
//! - macOS: IOKit `kIOPMAssertionTypePreventUserIdleDisplaySleep`.
//! - Linux (`dbus` feature): D-Bus `org.freedesktop.ScreenSaver.Inhibit` with
//!   `org.freedesktop.portal.Inhibit` (`suspend | idle`) fallback on Rune's background worker.
//! - `wasm32` and other unsupported targets: soft no-op (`KeepAwakeError::Unsupported`).
//!
//! A lock goes with the plugin half that took it.

#![forbid(unsafe_code)]

use std::cell::RefCell;
use std::collections::BTreeSet;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, PoisonError};

use rune::{KeepAwakeError, KeepAwakeGuard};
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
}

/// Held in a non-dropping `static` rather than TLS so Windows `ExitProcess` never runs
/// `KeepAwakeGuard::drop` against a torn-down idle-inhibit worker thread on panic/error exit.
/// Normal [`release`] still drops the inner guard when the last lease ends, and the OS releases
/// any remaining hold automatically when the process exits.
static GUARD: Mutex<Option<KeepAwakeGuard>> = Mutex::new(None);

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
        Some(Effect::Hold(reason)) => {
            let guard = match KeepAwakeGuard::display(&reason) {
                Ok(guard) => Some(guard),
                Err(KeepAwakeError::Unsupported(_)) => None,
                Err(err) => {
                    crate::tasks::log(format!("power: {err}"));
                    None
                }
            };
            let prev =
                std::mem::replace(&mut *GUARD.lock().unwrap_or_else(PoisonError::into_inner), guard);
            drop(prev);
        }
        Some(Effect::Let) => {
            let prev = GUARD.lock().unwrap_or_else(PoisonError::into_inner).take();
            drop(prev);
        }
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
