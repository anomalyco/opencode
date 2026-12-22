//! Browser SSE timer guards, event-loop yield, idle race, `Retry-After` parsing, and
//! interruptible retry sleeps for `wasm32` event streams.

use std::cell::RefCell;
use std::rc::Rc;
use std::time::Duration;

use wasm_bindgen::JsValue;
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
use super::machine::ClockSample;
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

fn is_idle_sentinel(answer: &Result<JsValue, JsValue>) -> bool {
    matches!(answer, Ok(v) if v.as_string().as_deref() == Some("idle"))
}

/// Cold idle-timeout confirmation tail outlined behind `Pin<Box<dyn Future>>` (via [`BoxFuture`],
/// `!Send` on `wasm32`) so [`with_idle`]'s non-timeout fast path keeps 1 `JsFuture` suspension
/// point and skips boxing the confirmation tail unless the idle timer fires.
///
/// Preserves the microtask re-race, the post-sleep/throttled-tab `setTimeout(0)` grace turn, and
/// [`ClearTimeout`] RAII disarming across `.await`.
#[cold]
#[inline(never)]
fn confirm_idle_timeout(
    promise: js_sys::Promise,
    idle: Duration,
    started: ClockSample,
    abort: &web_sys::AbortController,
) -> BoxFuture<'_, Result<JsValue, JsValue>> {
    Box::pin(async move {
        // Yield one microtask tick before declaring an idle abort so a Fetch chunk already
        // buffered on the same wake turn wins the race instead of killing a healthy stream.
        JsFuture::from(js_sys::Promise::resolve(&JsValue::UNDEFINED)).await.ok();
        let check = js_sys::Promise::resolve(&JsValue::from_str("idle"));
        let mut answer = JsFuture::from(js_sys::Promise::race(&js_sys::Array::of2(&promise, &check))).await;
        // On a sleeping laptop or throttled background tab (`Date.now()` jumped past
        // `performance.now()`, or a long idle timer overshot by >= 2 s), yield one macrotask turn
        // (`setTimeout(0)`) so queued Fetch IPC chunks and wake lifecycle events land first.
        if is_idle_sentinel(&answer) && idle >= Duration::from_secs(5) && !abort.signal().aborted() {
            let now = ClockSample::now();
            let idle_ms = idle.as_millis().min(u64::MAX as u128) as u64;
            let woke_from_sleep = now.sleep_jump_ms(started) >= 2_000 || now.elapsed_ms_since(started) >= idle_ms.saturating_add(2_000);
            if woke_from_sleep {
                let mut grace_handle = None;
                let grace = js_sys::Promise::new(&mut |resolve, _| {
                    grace_handle = web_sys::window().and_then(|w| {
                        w.set_timeout_with_callback_and_timeout_and_arguments_1(&resolve, 0, &JsValue::from_str("idle")).ok()
                    });
                    if grace_handle.is_none() {
                        resolve.call1(&JsValue::NULL, &JsValue::from_str("idle")).ok();
                    }
                });
                let _clear_grace = ClearTimeout(grace_handle);
                answer = JsFuture::from(js_sys::Promise::race(&js_sys::Array::of2(&promise, &grace))).await;
            }
        }
        answer
    })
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
        let started = ClockSample::now();
        let mut handle = None;
        let ms = idle.as_millis().min(i32::MAX as u128) as i32;
        let timer = js_sys::Promise::new(&mut |resolve, _| {
            handle = web_sys::window().and_then(|w| w.set_timeout_with_callback_and_timeout_and_arguments_1(&resolve, ms, &JsValue::from_str("idle")).ok());
            if handle.is_none() {
                resolve.call1(&JsValue::NULL, &JsValue::from_str("idle")).ok();
            }
        });
        let _clear = ClearTimeout(handle);
        let raced = js_sys::Promise::race(&js_sys::Array::of2(&promise, &timer));
        let mut answer = JsFuture::from(raced).await;
        if is_idle_sentinel(&answer) {
            answer = confirm_idle_timeout(promise, idle, started, abort).await;
        }
        match answer {
            Ok(v) if v.as_string().as_deref() == Some("idle") => {
                abort.abort();
                Err(Ok(WireKind::TimedOut))
            }
            Ok(v) => Ok(v),
            Err(e) => {
                abort.abort();
                Err(Err(e
                    .as_string()
                    .or_else(|| js_sys::Reflect::get(&e, &"message".into()).ok().and_then(|m| m.as_string()))
                    .unwrap_or_else(|| "connection failed".into())))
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
