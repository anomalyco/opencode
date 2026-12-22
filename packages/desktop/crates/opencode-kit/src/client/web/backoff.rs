//! Browser SSE timer guards, event-loop yield, idle race, `Retry-After` parsing, and
//! interruptible retry sleeps for `wasm32` event streams.

use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::time::Duration;

use wasm_bindgen::JsValue;
use wasm_bindgen::prelude::wasm_bindgen;
use wasm_bindgen_futures::JsFuture;

use super::lifecycle::{
    PageControl, clear_retry_wake, current_retry_generation, is_closed, is_parked,
    page_revision, register_parked_wake, register_retry_wake,
};

#[cold]
#[inline(never)]
pub(super) fn wait_until_resumed(control: &Rc<RefCell<PageControl>>) -> BoxFuture<'_, ()> {
    Box::pin(async move {
        while is_parked(control) && !is_closed(control) {
            let promise = js_sys::Promise::new(&mut |resolve, _| {
                if let Err(resolve) = register_parked_wake(control, resolve) {
                    resolve.call0(&JsValue::NULL).ok();
                }
            });
            JsFuture::from(promise).await.ok();
        }
    })
}
use crate::async_task::BoxFuture;
use crate::wire_error::{WireKind, parse_retry_after};

/// Cancels a `window.setTimeout` handle on drop so settled or aborted futures never leak timers.
pub(super) struct ClearTimeout(pub(super) Option<i32>);

impl Drop for ClearTimeout {
    fn drop(&mut self) {
        if let (Some(window), Some(h)) = (web_sys::window(), self.0) {
            window.clear_timeout_with_handle(h);
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum WaitOutcome {
    Elapsed,
    Interrupted,
}

/// Parses an RFC 9110 `Retry-After` response header (delta-seconds or HTTP-date) from a browser
/// `Response`, if present.
pub(super) fn parse_retry_after_header(resp: &web_sys::Response) -> Option<Duration> {
    resp.headers()
        .get("retry-after")
        .ok()
        .flatten()
        .and_then(|v| parse_retry_after(&v))
}

/// Sleeps for `dur` using a single cancellable `setTimeout`.
pub(super) async fn sleep_ms(dur: Duration) {
    let mut handle = None;
    let ms = dur.as_millis().min(i32::MAX as u128) as i32;
    let timer = js_sys::Promise::new(&mut |resolve, _| {
        handle = web_sys::window().and_then(|w| w.set_timeout_with_callback_and_timeout_and_arguments_0(&resolve, ms).ok());
        if handle.is_none() {
            resolve.call0(&JsValue::NULL).ok();
        }
    });
    let _clear = ClearTimeout(handle);
    JsFuture::from(timer).await.ok();
}

/// Yields one macrotask turn (`setTimeout(0)`) to the browser event loop so painting and input
/// stay responsive while decoding large (>256 KiB) SSE chunks on the main thread.
pub(super) async fn yield_main_thread() {
    let mut handle = None;
    let timer = js_sys::Promise::new(&mut |resolve, _| {
        handle = web_sys::window().and_then(|w| w.set_timeout_with_callback_and_timeout_and_arguments_0(&resolve, 0).ok());
        if handle.is_none() {
            resolve.call0(&JsValue::NULL).ok();
        }
    });
    let _clear = ClearTimeout(handle);
    JsFuture::from(timer).await.ok();
}

// Per-`AbortController` lazy-deadline idle watchdog. Steady-state streaming reads whose
// deadline does not move earlier than the already-armed `setTimeout` skip both `clearTimeout`
// and `setTimeout`; when the single timer fires early it re-arms for the remaining window, and
// when expired it runs the same microtask re-race and post-sleep `setTimeout(0)` grace turn.
// Timeouts reject with a module-private `Symbol` so fulfilled values (including `"idle"`) pass
// through directly without a wrapper object or `as_string()` check on the hot path.
#[wasm_bindgen(inline_js = r#"
const IDLE = Symbol('idle');
const MICRO_TICK = Symbol('micro');
const WATCHDOGS = new WeakMap();

function clearMainTimer(wd) {
  if (wd.timerId !== null) {
    clearTimeout(wd.timerId);
    wd.timerId = null;
    wd.timerDeadline = Infinity;
    wd.timerSeq = null;
  }
}

function clearGraceTimer(wd) {
  if (wd.graceId !== null) {
    clearTimeout(wd.graceId);
    wd.graceId = null;
  }
}

function isStale(wd, active) {
  return active.settled || wd.active !== active || wd.aborted;
}

function detachActive(active) {
  active.settled = true;
  active.controller = null;
  active.promise = null;
}

function abortReason(signal) {
  try {
    if (signal && signal.reason !== undefined) return signal.reason;
  } catch {}
  return new Error('aborted');
}

function clampDelta(now, start) {
  const delta = now - start;
  return Number.isFinite(delta) && delta > 0 ? Math.floor(delta) : 0;
}

function raceMicro(promise, wd, active, onTimeout) {
  Promise.race([promise, Promise.resolve(MICRO_TICK)]).then(
    (winner) => {
      if (winner === MICRO_TICK && !isStale(wd, active)) onTimeout();
    },
    () => {},
  );
}

function finishIdle(wd, active) {
  if (isStale(wd, active)) return;
  const controller = active.controller;
  detachActive(active);
  wd.active = null;
  clearGraceTimer(wd);
  try {
    controller.abort();
  } catch {}
  active.reject(IDLE);
}

function onAbort(wd, signal) {
  wd.aborted = true;
  clearMainTimer(wd);
  clearGraceTimer(wd);
  const active = wd.active;
  if (!active || active.settled) return;
  detachActive(active);
  wd.active = null;
  active.reject(abortReason(signal));
}

function onTick(wd) {
  const firedSeq = wd.timerSeq;
  wd.timerId = null;
  wd.timerDeadline = Infinity;
  wd.timerSeq = null;
  const active = wd.active;
  if (!active || active.settled || wd.aborted) return;
  // When a timer armed for this exact read fires, enter timeout confirmation directly (even if
  // `performance.now()` paused during sleep). Reused timers from an earlier read re-arm for the
  // remaining monotonic window unless wall-clock time shows a sleep past `idleMs`.
  if (firedSeq !== active.seq) {
    const nowMono = performance.now();
    const monoMs = clampDelta(nowMono, active.monoStart);
    const wallMs = clampDelta(Date.now(), active.wallStart);
    const sleptPastIdle = active.idleMs >= 5000 && wallMs - monoMs >= 2000 && wallMs >= active.idleMs;
    if (monoMs < active.idleMs && !sleptPastIdle) {
      const rem = Math.ceil(active.idleMs - monoMs);
      wd.timerDeadline = nowMono + rem;
      wd.timerSeq = active.seq;
      wd.timerId = setTimeout(wd.tick, rem);
      return;
    }
  }
  // Yield two microtask ticks (matching prior `Promise.race([promise, timer])` plus
  // `Promise.resolve(undefined)`) then run an explicit `Promise.race([promise, MICRO_TICK])`
  // so a Fetch chunk buffered or queued right after the timer callback wins the race.
  Promise.resolve().then(() => {
    if (isStale(wd, active)) return;
    Promise.resolve().then(() => {
      if (isStale(wd, active)) return;
      const promise = active.promise;
      raceMicro(promise, wd, active, () => {
        const signal = active.controller && active.controller.signal;
        if (active.idleMs >= 5000 && !(signal && signal.aborted)) {
          const postMono = clampDelta(performance.now(), active.monoStart);
          const postWall = clampDelta(Date.now(), active.wallStart);
          const sleepJump = postWall - postMono;
          const elapsed = postMono > postWall ? postMono : postWall;
          if (sleepJump >= 2000 || elapsed >= active.idleMs + 2000) {
            clearGraceTimer(wd);
            const grace = new Promise((resolveGrace) => {
              wd.graceId = setTimeout(() => {
                wd.graceId = null;
                resolveGrace(MICRO_TICK);
              }, 0);
            });
            Promise.race([promise, grace]).then(
              (graceWinner) => {
                if (graceWinner === MICRO_TICK && !isStale(wd, active)) {
                  raceMicro(promise, wd, active, () => finishIdle(wd, active));
                }
              },
              () => {},
            );
            return;
          }
        }
        finishIdle(wd, active);
      });
    });
  });
}

export function raceReadWithIdle(promise, idleMs, controller, seq) {
  let wd = WATCHDOGS.get(controller);
  const signal = controller.signal;
  if (!wd) {
    wd = {
      active: null,
      timerId: null,
      timerDeadline: Infinity,
      timerSeq: null,
      graceId: null,
      aborted: Boolean(signal && signal.aborted),
      tick: null,
    };
    wd.tick = () => onTick(wd);
    WATCHDOGS.set(controller, wd);
    if (!wd.aborted && signal && typeof signal.addEventListener === 'function') {
      signal.addEventListener('abort', () => onAbort(wd, signal), { once: true });
    }
  } else if (!wd.aborted && signal && signal.aborted) {
    wd.aborted = true;
    clearMainTimer(wd);
  }
  clearGraceTimer(wd);
  const ms = idleMs > 0 ? idleMs : 0;
  const monoStart = performance.now();
  const wallStart = Date.now();
  return new Promise((resolve, reject) => {
    const active = {
      seq,
      promise,
      monoStart,
      wallStart,
      idleMs: ms,
      settled: false,
      controller,
      reject,
    };
    promise.then(
      (value) => {
        if (active.settled) return;
        detachActive(active);
        if (wd.active === active) {
          wd.active = null;
          clearGraceTimer(wd);
        }
        resolve(value);
      },
      (err) => {
        if (active.settled) return;
        detachActive(active);
        if (wd.active === active) {
          wd.active = null;
          clearGraceTimer(wd);
        }
        reject(err);
      },
    );
    if (wd.aborted) {
      wd.active = null;
      Promise.resolve().then(() => {
        if (active.settled) return;
        detachActive(active);
        reject(abortReason(signal));
      });
      return;
    }
    wd.active = active;
    const wantDeadline = monoStart + ms;
    if (wd.timerId === null || wantDeadline < wd.timerDeadline) {
      clearMainTimer(wd);
      wd.timerDeadline = wantDeadline;
      wd.timerSeq = seq;
      wd.timerId = setTimeout(wd.tick, ms);
    }
  });
}

export function cancelReadIdle(controller, seq) {
  const wd = WATCHDOGS.get(controller);
  if (!wd || !wd.active || wd.active.seq !== seq) return;
  detachActive(wd.active);
  wd.active = null;
  clearMainTimer(wd);
  clearGraceTimer(wd);
}

export function isIdleSentinel(value) {
  return value === IDLE;
}
"#)]
extern "C" {
    #[wasm_bindgen(js_name = raceReadWithIdle)]
    fn race_read_with_idle(
        promise: &js_sys::Promise,
        idle_ms: u32,
        controller: &web_sys::AbortController,
        seq: u32,
    ) -> js_sys::Promise;

    #[wasm_bindgen(js_name = cancelReadIdle)]
    fn cancel_read_idle(controller: &web_sys::AbortController, seq: u32);

    #[wasm_bindgen(js_name = isIdleSentinel)]
    fn is_idle_sentinel(value: &JsValue) -> bool;
}

thread_local! {
    static NEXT_IDLE_SEQ: Cell<u32> = const { Cell::new(0) };
}

/// Disarms the active JS watchdog slot if a caller drops [`with_idle`] before settlement without
/// aborting `abort`. Left disarmed (`seq = None`) on normal settlement so subsequent reads on the
/// same `AbortController` reuse the armed timer without crossing back into JS.
struct CancelIdle<'a> {
    abort: &'a web_sys::AbortController,
    seq: Option<u32>,
}

impl Drop for CancelIdle<'_> {
    fn drop(&mut self) {
        if let Some(seq) = self.seq {
            cancel_read_idle(self.abort, seq);
        }
    }
}

#[cold]
#[inline(never)]
fn format_js_error(err: &JsValue) -> String {
    err.as_string()
        .or_else(|| js_sys::Reflect::get(err, &"message".into()).ok().and_then(|m| m.as_string()))
        .unwrap_or_else(|| "connection failed".into())
}

/// `promise`, or a timeout (aborting the request) after `idle` without an answer: `Ok(TimedOut)`;
/// `Err` is what the browser said when the promise failed, for the caller to type.
#[inline(never)]
pub(super) fn with_idle(
    promise: js_sys::Promise,
    idle: Duration,
    abort: &web_sys::AbortController,
) -> BoxFuture<'_, Result<JsValue, Result<WireKind, String>>> {
    Box::pin(async move {
        let seq = NEXT_IDLE_SEQ.with(|next| {
            let seq = next.get().wrapping_add(1);
            next.set(seq);
            seq
        });
        let ms = idle.as_millis().min(i32::MAX as u128) as u32;
        let mut cancel = CancelIdle { abort, seq: Some(seq) };
        let raced = race_read_with_idle(&promise, ms, abort, seq);
        drop(promise);
        let answer = JsFuture::from(raced).await;
        cancel.seq = None;
        match answer {
            Ok(v) => Ok(v),
            Err(e) if is_idle_sentinel(&e) => Err(Ok(WireKind::TimedOut)),
            Err(e) => {
                abort.abort();
                Err(Err(format_js_error(&e)))
            }
        }
    })
}

/// Sleeps up to `delay_ms` using one browser `setTimeout` raced against an event-driven wake
/// promise (zero periodic polling wakeups), returning immediately on `wake_reconnects()`, page
/// lifecycle resyncs, suspension, or hub shutdown.
#[cold]
#[inline(never)]
pub(super) fn wait_retry(
    control: &Rc<RefCell<PageControl>>,
    delay_ms: u64,
    generation: u64,
    revision: u64,
) -> BoxFuture<'_, WaitOutcome> {
    Box::pin(async move {
        if is_closed(control) {
            return WaitOutcome::Interrupted;
        }
        if is_parked(control) {
            wait_until_resumed(control).await;
            return WaitOutcome::Interrupted;
        }
        if current_retry_generation() != generation || page_revision(control) != revision {
            return WaitOutcome::Interrupted;
        }

        let mut handle = None;
        let ms = delay_ms.min(i32::MAX as u64) as i32;
        let timer = js_sys::Promise::new(&mut |resolve, _| {
            handle = web_sys::window().and_then(|w| {
                w.set_timeout_with_callback_and_timeout_and_arguments_1(&resolve, ms, &JsValue::from_str("timeout")).ok()
            });
            if handle.is_none() {
                resolve.call1(&JsValue::NULL, &JsValue::from_str("timeout")).ok();
            }
        });
        let _clear = ClearTimeout(handle);

        let wake_promise = js_sys::Promise::new(&mut |resolve, _| {
            if let Err(resolve) = register_retry_wake(control, generation, revision, resolve) {
                resolve.call0(&JsValue::NULL).ok();
            }
        });

        let raced = js_sys::Promise::race(&js_sys::Array::of2(&timer, &wake_promise));
        let answer = JsFuture::from(raced).await;
        clear_retry_wake(control);
        drop(_clear);

        if is_closed(control) {
            return WaitOutcome::Interrupted;
        }
        if is_parked(control) {
            wait_until_resumed(control).await;
            return WaitOutcome::Interrupted;
        }
        if answer.ok().and_then(|v| v.as_string()).as_deref() == Some("timeout")
            && current_retry_generation() == generation
            && page_revision(control) == revision
        {
            WaitOutcome::Elapsed
        } else {
            WaitOutcome::Interrupted
        }
    })
}
