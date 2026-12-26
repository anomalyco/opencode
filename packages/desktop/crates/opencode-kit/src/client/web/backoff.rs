//! Browser SSE timer guards, event-loop yield, idle race, `Retry-After` parsing, and
//! interruptible retry sleeps for `wasm32` event streams.

use std::cell::{Cell, RefCell};
use std::future::poll_fn;
use std::pin::pin;
use std::rc::Rc;
use std::task::{Poll, Waker};
use std::time::Duration;

use wasm_bindgen::closure::Closure;
use wasm_bindgen::prelude::wasm_bindgen;
use wasm_bindgen::{JsCast, JsValue};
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

// Minimal `WeakMap` + `{ once: true }` `'abort'` bridge so Rust keys per-`AbortController`
// watchdogs without holding a strong reference to the controller or adding `web-sys` features.
// All state, clocks (`ClockSample`), timers (`web_sys::Window`), and transitions live in Rust.
#[wasm_bindgen(inline_js = r#"
const IDS = new WeakMap();
let next = 0;
export function watchController(c, onAbort) {
  const sig = c.signal;
  if (sig && sig.aborted) return 0;
  let id = IDS.get(c);
  if (id) return id;
  next = (next + 1) >>> 0 || 1;
  id = next;
  IDS.set(c, id);
  if (sig) sig.addEventListener('abort', () => onAbort(id), { once: true });
  return id;
}
"#)]
extern "C" {
    #[wasm_bindgen(js_name = watchController)]
    fn watch_controller(controller: &web_sys::AbortController, on_abort: &js_sys::Function) -> u32;
}

#[derive(Clone, Copy)]
struct ArmedTimer {
    handle: i32,
    deadline_mono_ms: u64,
    armed_seq: u32,
}

struct ActiveRead {
    seq: u32,
    started: ClockSample,
    idle_ms: u64,
    waker: Waker,
}

/// Explicit per-`AbortController` lazy-deadline watchdog state.
enum WatchdogState {
    /// Active read waiting on `promise` while `timer` is armed in `window`.
    Waiting { timer: ArmedTimer, read: ActiveRead },
    /// Transient synchronous state between deciding to arm a timer and storing its handle.
    Arming { read: ActiveRead, deadline_mono_ms: u64, arm_id: u32 },
    /// Prior read settled; `timer` remains armed so the next read can reuse it.
    Idle { timer: ArmedTimer },
    /// Timer fired (or could not be armed) for `seq`; `with_idle` will run timeout confirmation.
    Expired { seq: u32 },
    /// Terminal state (aborted, idle-evicted, cancelled, or expired-consumed); drop from table.
    Closed,
}

enum WatchdogEvent {
    BeginRead(ActiveRead),
    FinishRead { seq: u32 },
    CancelRead { seq: u32 },
    TimerTick { now: ClockSample, arm_id: u32 },
    TimerArmed { handle: i32, arm_id: u32 },
    TimerArmFailed { arm_id: u32 },
    Abort,
}

enum WatchdogEffect {
    None,
    Busy,
    Clear(i32),
    Arm { ms: u64, arm_id: u32 },
    ReplaceTimer { clear: i32, arm_ms: u64, arm_id: u32 },
    Wake(Waker),
    ClearAndWake { clear: i32, wake: Waker },
}

enum ArmResult {
    Armed,
    Failed,
    Discarded,
}

enum BeginOutcome {
    Armed,
    Busy,
    Expired,
    Aborted,
}

enum ReadPoll {
    Pending,
    Expired,
    Aborted,
}

enum RaceOutcome {
    Read(Result<JsValue, JsValue>),
    Busy,
    TimerFired,
    Aborted,
}

struct Watchdog {
    id: u32,
    epoch: ClockSample,
    state: WatchdogState,
}

thread_local! {
    static NEXT_IDLE_SEQ: Cell<u32> = const { Cell::new(0) };
    static WATCHDOGS: RefCell<Vec<Watchdog>> = const { RefCell::new(Vec::new()) };
    // Single process-wide re-entrant callbacks (never dropped while executing, zero per-stream closures).
    static TICK_CB: Closure<dyn Fn(u32)> = Closure::wrap(Box::new(on_timer_tick) as Box<dyn Fn(u32)>);
    static ABORT_CB: Closure<dyn Fn(u32)> = Closure::wrap(Box::new(on_abort) as Box<dyn Fn(u32)>);
}

/// Recovers monotonic elapsed ms from [`ClockSample`] without exposing its private fields:
/// `elapsed = max(mono, wall)` and `sleep_jump = wall.saturating_sub(mono)`, so
/// `elapsed.saturating_sub(sleep_jump) == mono` regardless of wall-clock drift.
fn mono_ms_since(later: ClockSample, earlier: ClockSample) -> u64 {
    later.elapsed_ms_since(earlier).saturating_sub(later.sleep_jump_ms(earlier))
}

fn step_watchdog(state: &mut WatchdogState, epoch: ClockSample, event: WatchdogEvent) -> WatchdogEffect {
    let prev = std::mem::replace(state, WatchdogState::Closed);
    let (next, effect) = match (prev, event) {
        (WatchdogState::Idle { timer }, WatchdogEvent::BeginRead(read)) => {
            let want = mono_ms_since(read.started, epoch).saturating_add(read.idle_ms);
            if want < timer.deadline_mono_ms {
                let arm_ms = read.idle_ms;
                let arm_id = read.seq;
                (
                    WatchdogState::Arming { read, deadline_mono_ms: want, arm_id },
                    WatchdogEffect::ReplaceTimer { clear: timer.handle, arm_ms, arm_id },
                )
            } else {
                (WatchdogState::Waiting { timer, read }, WatchdogEffect::None)
            }
        }
        (
            active @ (WatchdogState::Waiting { .. } | WatchdogState::Arming { .. } | WatchdogState::Expired { .. }),
            WatchdogEvent::BeginRead(_),
        ) => (active, WatchdogEffect::Busy),
        (WatchdogState::Closed, WatchdogEvent::BeginRead(read)) => {
            let want = mono_ms_since(read.started, epoch).saturating_add(read.idle_ms);
            let arm_ms = read.idle_ms;
            let arm_id = read.seq;
            (
                WatchdogState::Arming { read, deadline_mono_ms: want, arm_id },
                WatchdogEffect::Arm { ms: arm_ms, arm_id },
            )
        }
        (WatchdogState::Waiting { timer, read }, WatchdogEvent::FinishRead { seq }) if read.seq == seq => {
            (WatchdogState::Idle { timer }, WatchdogEffect::None)
        }
        (WatchdogState::Expired { seq: exp }, WatchdogEvent::FinishRead { seq }) if exp == seq => {
            (WatchdogState::Closed, WatchdogEffect::None)
        }
        (WatchdogState::Waiting { timer, read }, WatchdogEvent::CancelRead { seq }) if read.seq == seq => {
            (WatchdogState::Closed, WatchdogEffect::Clear(timer.handle))
        }
        (WatchdogState::Expired { seq: exp }, WatchdogEvent::CancelRead { seq }) if exp == seq => {
            (WatchdogState::Closed, WatchdogEffect::None)
        }
        (WatchdogState::Arming { read, .. }, WatchdogEvent::CancelRead { seq }) if read.seq == seq => {
            (WatchdogState::Closed, WatchdogEffect::None)
        }
        (WatchdogState::Idle { .. }, WatchdogEvent::TimerTick { .. }) => {
            (WatchdogState::Closed, WatchdogEffect::None)
        }
        (WatchdogState::Waiting { timer, read }, WatchdogEvent::TimerTick { now, arm_id }) => {
            // When the timer armed for this exact read fires, expire directly even if
            // `performance.now()` paused during sleep. Reused timers from an earlier read re-arm
            // for the remaining monotonic window unless wall-clock time shows a sleep past `idle_ms`.
            if timer.armed_seq != read.seq {
                let elapsed = now.elapsed_ms_since(read.started);
                let sleep_jump = now.sleep_jump_ms(read.started);
                let mono_ms = elapsed.saturating_sub(sleep_jump);
                let slept_past_idle = read.idle_ms >= 5_000 && sleep_jump >= 2_000 && elapsed >= read.idle_ms;
                if mono_ms < read.idle_ms && !slept_past_idle {
                    let rem = read.idle_ms - mono_ms;
                    let deadline = mono_ms_since(now, epoch).saturating_add(rem);
                    *state = WatchdogState::Arming { read, deadline_mono_ms: deadline, arm_id };
                    return WatchdogEffect::Arm { ms: rem, arm_id };
                }
            }
            (WatchdogState::Expired { seq: read.seq }, WatchdogEffect::Wake(read.waker))
        }
        (
            WatchdogState::Arming { read, deadline_mono_ms, arm_id: expected },
            WatchdogEvent::TimerArmed { handle, arm_id },
        ) if expected == arm_id => {
            let timer = ArmedTimer { handle, deadline_mono_ms, armed_seq: read.seq };
            (WatchdogState::Waiting { timer, read }, WatchdogEffect::None)
        }
        (other, WatchdogEvent::TimerArmed { handle, .. }) => (other, WatchdogEffect::Clear(handle)),
        (WatchdogState::Arming { read, arm_id: expected, .. }, WatchdogEvent::TimerArmFailed { arm_id })
            if expected == arm_id =>
        {
            (WatchdogState::Expired { seq: read.seq }, WatchdogEffect::Wake(read.waker))
        }
        (WatchdogState::Waiting { timer, read }, WatchdogEvent::Abort) => {
            (WatchdogState::Closed, WatchdogEffect::ClearAndWake { clear: timer.handle, wake: read.waker })
        }
        (WatchdogState::Idle { timer }, WatchdogEvent::Abort) => {
            (WatchdogState::Closed, WatchdogEffect::Clear(timer.handle))
        }
        (WatchdogState::Arming { read, .. }, WatchdogEvent::Abort) => {
            (WatchdogState::Closed, WatchdogEffect::Wake(read.waker))
        }
        (WatchdogState::Expired { .. } | WatchdogState::Closed, WatchdogEvent::Abort) => {
            (WatchdogState::Closed, WatchdogEffect::None)
        }
        (other, _) => (other, WatchdogEffect::None),
    };
    *state = next;
    effect
}

fn next_seq() -> u32 {
    NEXT_IDLE_SEQ.with(|next| {
        let seq = next.get().wrapping_add(1);
        next.set(seq);
        seq
    })
}

fn register_controller(abort: &web_sys::AbortController) -> u32 {
    ABORT_CB.with(|cb| watch_controller(abort, cb.as_ref().unchecked_ref()))
}

fn clear_browser_timer(handle: i32) {
    if let Some(window) = web_sys::window() {
        window.clear_timeout_with_handle(handle);
    }
}

fn arm_browser_timer(id: u32, delay_ms: u64) -> Option<i32> {
    let window = web_sys::window()?;
    let ms = delay_ms.min(i32::MAX as u64) as i32;
    TICK_CB.with(|cb| {
        window
            .set_timeout_with_callback_and_timeout_and_arguments_1(cb.as_ref().unchecked_ref(), ms, &JsValue::from(id))
            .ok()
    })
}

fn apply_event_or(id: u32, event: WatchdogEvent, on_missing: WatchdogEffect) -> WatchdogEffect {
    WATCHDOGS.with(|slot| {
        let mut list = slot.borrow_mut();
        let Some(idx) = list.iter().position(|entry| entry.id == id) else {
            return on_missing;
        };
        let epoch = list[idx].epoch;
        let effect = step_watchdog(&mut list[idx].state, epoch, event);
        if matches!(list[idx].state, WatchdogState::Closed) {
            list.swap_remove(idx);
            if list.capacity() > 16 && list.len() <= 4 {
                list.shrink_to(8);
            }
        }
        effect
    })
}

fn arm_and_record(id: u32, arm_id: u32, delay_ms: u64, wake_on_fail: bool) -> ArmResult {
    if let Some(handle) = arm_browser_timer(id, delay_ms) {
        let effect = apply_event_or(
            id,
            WatchdogEvent::TimerArmed { handle, arm_id },
            WatchdogEffect::Clear(handle),
        );
        if let WatchdogEffect::Clear(stale) = effect {
            clear_browser_timer(stale);
            return ArmResult::Discarded;
        }
        return ArmResult::Armed;
    }
    // `ActiveRead::waker` is unconditional, so a matched `Arming -> Expired` transition always
    // yields `Wake`; any other result means the entry was missing, aborted, or re-armed.
    if let WatchdogEffect::Wake(waker) =
        apply_event_or(id, WatchdogEvent::TimerArmFailed { arm_id }, WatchdogEffect::None)
    {
        if wake_on_fail {
            waker.wake();
        }
        return ArmResult::Failed;
    }
    ArmResult::Discarded
}

fn run_effect(id: u32, effect: WatchdogEffect) {
    match effect {
        WatchdogEffect::None | WatchdogEffect::Busy => {}
        WatchdogEffect::Clear(handle) => clear_browser_timer(handle),
        WatchdogEffect::Arm { ms, arm_id } => {
            arm_and_record(id, arm_id, ms, true);
        }
        WatchdogEffect::ReplaceTimer { clear, arm_ms, arm_id } => {
            clear_browser_timer(clear);
            arm_and_record(id, arm_id, arm_ms, true);
        }
        WatchdogEffect::Wake(waker) => waker.wake(),
        WatchdogEffect::ClearAndWake { clear, wake } => {
            clear_browser_timer(clear);
            wake.wake();
        }
    }
}

fn dispatch_event(id: u32, event: WatchdogEvent) {
    run_effect(id, apply_event_or(id, event, WatchdogEffect::None));
}

fn on_timer_tick(id: u32) {
    dispatch_event(id, WatchdogEvent::TimerTick { now: ClockSample::now(), arm_id: next_seq() });
}

fn on_abort(id: u32) {
    dispatch_event(id, WatchdogEvent::Abort);
}

fn arm_result_to_begin(result: ArmResult) -> BeginOutcome {
    match result {
        ArmResult::Armed => BeginOutcome::Armed,
        ArmResult::Failed => BeginOutcome::Expired,
        ArmResult::Discarded => BeginOutcome::Aborted,
    }
}

fn begin_read(id: u32, seq: u32, started: ClockSample, idle_ms: u64, waker: Waker) -> BeginOutcome {
    let read = ActiveRead { seq, started, idle_ms, waker };
    let effect = WATCHDOGS.with(|slot| {
        let mut list = slot.borrow_mut();
        if let Some(entry) = list.iter_mut().find(|entry| entry.id == id) {
            return step_watchdog(&mut entry.state, entry.epoch, WatchdogEvent::BeginRead(read));
        }
        list.push(Watchdog {
            id,
            epoch: started,
            state: WatchdogState::Arming { read, deadline_mono_ms: idle_ms, arm_id: seq },
        });
        WatchdogEffect::Arm { ms: idle_ms, arm_id: seq }
    });
    match effect {
        WatchdogEffect::Busy => BeginOutcome::Busy,
        WatchdogEffect::Arm { ms, arm_id } => arm_result_to_begin(arm_and_record(id, arm_id, ms, false)),
        WatchdogEffect::ReplaceTimer { clear, arm_ms, arm_id } => {
            clear_browser_timer(clear);
            arm_result_to_begin(arm_and_record(id, arm_id, arm_ms, false))
        }
        other => {
            run_effect(id, other);
            BeginOutcome::Armed
        }
    }
}

fn poll_read_state(id: u32, seq: u32, waker: &Waker) -> ReadPoll {
    WATCHDOGS.with(|slot| {
        let mut list = slot.borrow_mut();
        let Some(entry) = list.iter_mut().find(|entry| entry.id == id) else {
            return ReadPoll::Aborted;
        };
        match &mut entry.state {
            WatchdogState::Waiting { read, .. } | WatchdogState::Arming { read, .. } if read.seq == seq => {
                if !read.waker.will_wake(waker) {
                    read.waker.clone_from(waker);
                }
                ReadPoll::Pending
            }
            WatchdogState::Expired { seq: exp } if *exp == seq => ReadPoll::Expired,
            _ => ReadPoll::Pending,
        }
    })
}

/// Disarms and clears the armed timer if a caller drops [`with_idle`] before settlement without
/// aborting the controller. Taken on normal completion so subsequent reads reuse the armed timer.
struct CancelWatchdog {
    id: u32,
    seq: Option<u32>,
}

impl Drop for CancelWatchdog {
    fn drop(&mut self) {
        if let Some(seq) = self.seq {
            dispatch_event(self.id, WatchdogEvent::CancelRead { seq });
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

#[cold]
#[inline(never)]
fn abort_reason_message(abort: &web_sys::AbortController) -> String {
    let signal: JsValue = abort.signal().into();
    match js_sys::Reflect::get(&signal, &"reason".into()) {
        Ok(reason) if !reason.is_undefined() => format_js_error(&reason),
        _ => "aborted".into(),
    }
}

fn finish_read_answer(
    answer: Result<JsValue, JsValue>,
    abort: &web_sys::AbortController,
) -> Result<JsValue, Result<WireKind, String>> {
    match answer {
        Ok(v) => Ok(v),
        Err(e) => {
            abort.abort();
            Err(Err(format_js_error(&e)))
        }
    }
}

fn finish_confirmed(
    confirmed: Option<Result<JsValue, JsValue>>,
    abort: &web_sys::AbortController,
) -> Result<JsValue, Result<WireKind, String>> {
    match confirmed {
        None => {
            abort.abort();
            Err(Ok(WireKind::TimedOut))
        }
        Some(answer) => finish_read_answer(answer, abort),
    }
}

/// Cold standalone single-read timer fallback used when another read is already active on the same
/// `AbortController`, so both concurrent reads keep independent timeouts without displacing each
/// other's waker.
#[cold]
#[inline(never)]
fn with_idle_standalone(
    promise: js_sys::Promise,
    idle: Duration,
    started: ClockSample,
    abort: &web_sys::AbortController,
) -> BoxFuture<'_, Result<JsValue, Result<WireKind, String>>> {
    Box::pin(async move {
        let sentinel: JsValue = js_sys::Object::new().into();
        let mut handle = None;
        let ms = idle.as_millis().min(i32::MAX as u128) as i32;
        let timer = js_sys::Promise::new(&mut |resolve, _| {
            handle = web_sys::window().and_then(|w| {
                w.set_timeout_with_callback_and_timeout_and_arguments_1(&resolve, ms, &sentinel).ok()
            });
            if handle.is_none() {
                resolve.call1(&JsValue::NULL, &sentinel).ok();
            }
        });
        let clear = ClearTimeout(handle);
        let answer = JsFuture::from(js_sys::Promise::race(&js_sys::Array::of2(&promise, &timer))).await;
        drop(clear);
        if matches!(&answer, Ok(v) if js_sys::Object::is(v, &sentinel)) {
            return finish_confirmed(confirm_idle_timeout(promise, idle, started, abort).await, abort);
        }
        finish_read_answer(answer, abort)
    })
}

#[cold]
#[inline(never)]
fn with_idle_aborted(
    promise: js_sys::Promise,
    abort: &web_sys::AbortController,
) -> BoxFuture<'_, Result<JsValue, Result<WireKind, String>>> {
    Box::pin(async move {
        let sentinel: JsValue = js_sys::Object::new().into();
        let check = js_sys::Promise::resolve(&sentinel);
        match JsFuture::from(js_sys::Promise::race(&js_sys::Array::of2(&promise, &check))).await {
            Ok(v) if js_sys::Object::is(&v, &sentinel) => Err(Err(abort_reason_message(abort))),
            answer => finish_read_answer(answer, abort),
        }
    })
}

/// Cold idle-timeout confirmation tail outlined behind `Pin<Box<dyn Future>>` (via [`BoxFuture`],
/// `!Send` on `wasm32`). Uses a fresh private JS object sentinel (matching `client::mcp::web`) so
/// a read fulfilling with literal `"idle"` cannot spoof a timeout. Returns `None` on confirmed
/// timeout, preserving the explicit microtask `Promise.race`, the post-sleep/throttled-tab
/// `setTimeout(0)` grace turn, and [`ClearTimeout`] RAII disarming across `.await`.
#[cold]
#[inline(never)]
fn confirm_idle_timeout(
    promise: js_sys::Promise,
    idle: Duration,
    started: ClockSample,
    abort: &web_sys::AbortController,
) -> BoxFuture<'_, Option<Result<JsValue, JsValue>>> {
    Box::pin(async move {
        let sentinel: JsValue = js_sys::Object::new().into();
        let is_sentinel = |ans: &Result<JsValue, JsValue>| {
            matches!(ans, Ok(v) if js_sys::Object::is(v, &sentinel))
        };
        // Yield one microtask tick before declaring an idle abort so a Fetch chunk already
        // buffered on the same wake turn wins the race instead of killing a healthy stream.
        JsFuture::from(js_sys::Promise::resolve(&JsValue::UNDEFINED)).await.ok();
        let check = js_sys::Promise::resolve(&sentinel);
        let mut answer = JsFuture::from(js_sys::Promise::race(&js_sys::Array::of2(&promise, &check))).await;
        // On a sleeping laptop or throttled background tab (`Date.now()` jumped past
        // `performance.now()`, or a long idle timer overshot by >= 2 s), yield one macrotask turn
        // (`setTimeout(0)`) so queued Fetch IPC chunks and wake lifecycle events land first.
        if is_sentinel(&answer) && idle >= Duration::from_secs(5) && !abort.signal().aborted() {
            let now = ClockSample::now();
            let idle_ms = idle.as_millis().min(u64::MAX as u128) as u64;
            let woke_from_sleep =
                now.sleep_jump_ms(started) >= 2_000 || now.elapsed_ms_since(started) >= idle_ms.saturating_add(2_000);
            if woke_from_sleep {
                let mut grace_handle = None;
                let grace = js_sys::Promise::new(&mut |resolve, _| {
                    grace_handle = web_sys::window().and_then(|w| {
                        w.set_timeout_with_callback_and_timeout_and_arguments_1(&resolve, 0, &sentinel).ok()
                    });
                    if grace_handle.is_none() {
                        resolve.call1(&JsValue::NULL, &sentinel).ok();
                    }
                });
                let _clear_grace = ClearTimeout(grace_handle);
                answer = JsFuture::from(js_sys::Promise::race(&js_sys::Array::of2(&promise, &grace))).await;
            }
        }
        (!is_sentinel(&answer)).then_some(answer)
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
        let id = register_controller(abort);
        if id == 0 {
            return with_idle_aborted(promise, abort).await;
        }
        let started = ClockSample::now();
        let seq = next_seq();
        let idle_ms = idle.as_millis().min(u64::MAX as u128) as u64;
        let (outcome, was_registered) = {
            let mut read_fut = pin!(JsFuture::from(promise.clone()));
            let mut cancel = CancelWatchdog { id, seq: None };
            let outcome = poll_fn(|cx| {
                if let Poll::Ready(res) = read_fut.as_mut().poll(cx) {
                    return Poll::Ready(RaceOutcome::Read(res));
                }
                if cancel.seq.is_none() {
                    return match begin_read(id, seq, started, idle_ms, cx.waker().clone()) {
                        BeginOutcome::Armed => {
                            cancel.seq = Some(seq);
                            Poll::Pending
                        }
                        BeginOutcome::Expired => {
                            cancel.seq = Some(seq);
                            Poll::Ready(RaceOutcome::TimerFired)
                        }
                        BeginOutcome::Busy => Poll::Ready(RaceOutcome::Busy),
                        BeginOutcome::Aborted => Poll::Ready(RaceOutcome::Aborted),
                    };
                }
                match poll_read_state(id, seq, cx.waker()) {
                    ReadPoll::Pending => Poll::Pending,
                    ReadPoll::Expired => Poll::Ready(RaceOutcome::TimerFired),
                    ReadPoll::Aborted => Poll::Ready(RaceOutcome::Aborted),
                }
            })
            .await;
            (outcome, cancel.seq.take().is_some())
        };
        match outcome {
            RaceOutcome::Read(answer) => {
                if was_registered {
                    dispatch_event(id, WatchdogEvent::FinishRead { seq });
                }
                drop(promise);
                finish_read_answer(answer, abort)
            }
            RaceOutcome::Busy => with_idle_standalone(promise, idle, started, abort).await,
            RaceOutcome::TimerFired => {
                if was_registered {
                    dispatch_event(id, WatchdogEvent::FinishRead { seq });
                }
                finish_confirmed(confirm_idle_timeout(promise, idle, started, abort).await, abort)
            }
            RaceOutcome::Aborted => {
                drop(promise);
                Err(Err(abort_reason_message(abort)))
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
