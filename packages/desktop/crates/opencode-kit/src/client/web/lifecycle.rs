//! Browser DOM lifecycle listeners, single-flight `/api/info` resume probes, stream abort guards,
//! and event-driven retry wakeups for `wasm32` SSE streams.

use std::cell::RefCell;
use std::rc::{Rc, Weak};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::Duration;

use wasm_bindgen::closure::Closure;
use wasm_bindgen::{JsCast, JsValue};
use wasm_bindgen_futures::JsFuture;

use super::machine::{ClockSample, PageEffect, PageEvent, PageState, Visibility, page_step};
use super::{ClearTimeout, ProbePolicy};
use crate::client::Server;
use crate::client::worker::CONNECT_TIMEOUT;

/// Hard bound for the non-disruptive `/api/info` resume probe.
const PROBE_TIMEOUT: Duration = Duration::from_millis(1_500);

static RETRY: AtomicU64 = AtomicU64::new(0);
static NEXT_STREAM_ID: AtomicU64 = AtomicU64::new(1);

thread_local! {
    static CONTROLS: RefCell<Vec<Weak<RefCell<PageControl>>>> = const { RefCell::new(Vec::new()) };
}

/// `Send + Sync` shutdown handle for one spawned `wasm32` SSE stream task. Calling [`close`]
/// marks the stream closed, aborts any active fetch or probe, and wakes any parked
/// `wait_until_resumed` or sleeping `wait_retry` promise so DOM listeners drop immediately.
pub(in crate::client) struct WebStreamHandle {
    id: u64,
    closed: Arc<AtomicBool>,
}

impl WebStreamHandle {
    pub(super) fn new() -> (Self, u64, Arc<AtomicBool>) {
        let id = NEXT_STREAM_ID.fetch_add(1, Ordering::Relaxed);
        let closed = Arc::new(AtomicBool::new(false));
        (Self { id, closed: Arc::clone(&closed) }, id, closed)
    }

    pub(in crate::client) fn close(&self) {
        if !self.closed.swap(true, Ordering::AcqRel) {
            shutdown_control(self.id);
        }
    }
}

fn shutdown_control(id: u64) {
    let target = CONTROLS.with(|list| {
        let mut list = list.borrow_mut();
        let mut found = None;
        list.retain(|weak| {
            let Some(ctrl) = weak.upgrade() else { return false };
            if ctrl.try_borrow().is_ok_and(|c| c.id == id) {
                found = Some(ctrl);
                return false;
            }
            true
        });
        if list.capacity() > 16 && list.len() <= 4 {
            list.shrink_to(8);
        }
        found
    });
    if let Some(ctrl) = target {
        apply_page_event_inner(&ctrl, PageEvent::Close, false);
    }
}

pub(super) fn current_retry_generation() -> u64 {
    RETRY.load(Ordering::Relaxed)
}

fn register_control(control: &Rc<RefCell<PageControl>>) {
    CONTROLS.with(|list| {
        let mut list = list.borrow_mut();
        if list.len() >= 8 {
            list.retain(|w| w.strong_count() > 0);
        }
        list.push(Rc::downgrade(control));
    });
}

/// Wakes every sleeping browser SSE retry immediately at 0 ms (e.g. after Sign In, `Online`, or
/// `NetworkChanged`) without polling timers.
pub(in crate::client) fn wake_reconnects() {
    RETRY.fetch_add(1, Ordering::Relaxed);
    let (wakes, offline_to_wake) = CONTROLS.with(|list| {
        let mut list = list.borrow_mut();
        let mut wakes: Vec<js_sys::Function> = Vec::new();
        let mut offline: Vec<Rc<RefCell<PageControl>>> = Vec::new();
        list.retain(|weak| {
            let Some(ctrl) = weak.upgrade() else { return false };
            if let Ok(mut c) = ctrl.try_borrow_mut() {
                if let Some(w) = c.retry_wake.take() {
                    wakes.push(w);
                }
                if c.state.is_offline() && is_online_for(c.loopback) {
                    offline.push(Rc::clone(&ctrl));
                }
            }
            true
        });
        if list.capacity() > 16 && list.len() <= 4 {
            list.shrink_to(8);
        }
        (wakes, offline)
    });
    for wake in wakes {
        wake.call0(&JsValue::NULL).ok();
    }
    let now = ClockSample::now();
    for ctrl in offline_to_wake {
        apply_page_event_inner(&ctrl, PageEvent::Online { now }, false);
    }
}

fn is_window_online(window: &web_sys::Window, loopback: bool) -> bool {
    loopback || window.navigator().on_line()
}

fn is_online_for(loopback: bool) -> bool {
    loopback || web_sys::window().is_none_or(|w| w.navigator().on_line())
}

/// Phase of the current `/api/event` attempt registered with [`PageControl`].
enum ActiveStream {
    /// Opening HTTP connection / awaiting `server.connected` handshake.
    Connecting { token: u64, abort: web_sys::AbortController, started: ClockSample },
    /// `server.connected` received; stream is live.
    Connected { token: u64, abort: web_sys::AbortController },
}

impl ActiveStream {
    fn token(&self) -> u64 {
        match self {
            Self::Connecting { token, .. } | Self::Connected { token, .. } => *token,
        }
    }

    fn into_abort(self) -> web_sys::AbortController {
        match self {
            Self::Connecting { abort, .. } | Self::Connected { abort, .. } => abort,
        }
    }
}

/// Single-flight state of the bounded 1.5 s non-disruptive `/api/info` resume probe.
enum ProbeState {
    Idle,
    InFlight { probe_id: u64, stream_token: u64, abort: web_sys::AbortController },
}

fn cancel_probe(probe: &mut ProbeState) -> Option<web_sys::AbortController> {
    match std::mem::replace(probe, ProbeState::Idle) {
        ProbeState::Idle => None,
        ProbeState::InFlight { abort, .. } => Some(abort),
    }
}

struct ProbeLaunch {
    probe_id: u64,
    server: Server,
    stream_token: u64,
    start_activity_seq: u64,
    start_network_epoch: u64,
    abort: web_sys::AbortController,
}

/// Whether `PageControl` deliberately aborted a stream token for a lifecycle resync or browser
/// freeze/pagehide suspension (as opposed to an offline drop or transport error), so `events()`
/// can reopen at 0 ms without emitting a false `Incoming::StreamDown`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum LastAbort {
    #[default]
    None,
    Resync { token: u64 },
}

pub(super) struct PageControl {
    id: u64,
    closed: Arc<AtomicBool>,
    server: Server,
    loopback: bool,
    state: PageState,
    active: Option<ActiveStream>,
    last_abort: LastAbort,
    probe: ProbeState,
    retry_wake: Option<js_sys::Function>,
    next_token: u64,
    revision: u64,
    activity_seq: u64,
    network_epoch: u64,
}

impl PageControl {
    pub(super) fn new(id: u64, closed: Arc<AtomicBool>, server: Server, loopback: bool) -> Rc<RefCell<Self>> {
        let now = ClockSample::now();
        let initial_page = match web_sys::window() {
            Some(win) => {
                let hidden = win.document().is_some_and(|doc| doc.hidden());
                if !is_window_online(&win, loopback) {
                    PageState::Offline { visibility: Visibility::from_visible(!hidden), wake: None }
                } else if hidden {
                    PageState::Background { last_activity: now }
                } else {
                    PageState::Foreground { last_activity: now }
                }
            }
            None => PageState::Foreground { last_activity: now },
        };
        let control = Rc::new(RefCell::new(Self {
            id,
            closed,
            server,
            loopback,
            state: initial_page,
            active: None,
            last_abort: LastAbort::None,
            probe: ProbeState::Idle,
            retry_wake: None,
            next_token: 0,
            revision: 0,
            activity_seq: 0,
            network_epoch: 0,
        }));
        register_control(&control);
        control
    }

    fn abort_active(&mut self, mark_resync: bool) -> Option<web_sys::AbortController> {
        let active = self.active.take()?;
        self.last_abort = if mark_resync { LastAbort::Resync { token: active.token() } } else { LastAbort::None };
        Some(active.into_abort())
    }
}

pub(super) fn apply_page_event(control: &Rc<RefCell<PageControl>>, event: PageEvent) {
    apply_page_event_inner(control, event, true);
}

fn apply_page_event_inner(control: &Rc<RefCell<PageControl>>, event: PageEvent, notify_global_wake: bool) {
    let (wake_global, stream_abort, probe_abort, retry_wake, parked_wake, probe_launch) = {
        let mut ctrl = control.borrow_mut();
        match &event {
            PageEvent::Activity { .. } => ctrl.activity_seq = ctrl.activity_seq.wrapping_add(1),
            PageEvent::Online { .. } | PageEvent::Offline | PageEvent::NetworkChange { .. } => {
                ctrl.network_epoch = ctrl.network_epoch.wrapping_add(1);
            }
            _ => {}
        }
        let (effect, parked_wake) = page_step(&mut ctrl.state, event);
        match effect {
            PageEffect::None => (false, None, None, None, parked_wake, None),
            PageEffect::Wake => {
                ctrl.revision = ctrl.revision.wrapping_add(1);
                let retry_wake = ctrl.retry_wake.take();
                (true, None, None, retry_wake, parked_wake, None)
            }
            PageEffect::Suspend | PageEffect::Close => {
                ctrl.revision = ctrl.revision.wrapping_add(1);
                // Freeze/pagehide suspension is a deliberate lifecycle pause, not a transport
                // failure; `Offline` still reports `StreamDown` so the UI reflects offline state.
                let mark_resync = matches!(effect, PageEffect::Suspend) && !ctrl.state.is_offline();
                let stream_abort = ctrl.abort_active(mark_resync);
                let probe_abort = cancel_probe(&mut ctrl.probe);
                let retry_wake = ctrl.retry_wake.take();
                (false, stream_abort, probe_abort, retry_wake, parked_wake, None)
            }
            PageEffect::ResyncConnected => {
                ctrl.revision = ctrl.revision.wrapping_add(1);
                let now = ClockSample::now();
                let connect_ms = CONNECT_TIMEOUT.as_millis() as u64;
                let should_abort = match &ctrl.active {
                    Some(ActiveStream::Connected { .. }) => true,
                    Some(ActiveStream::Connecting { started, .. }) => now.elapsed_ms_since(*started) >= connect_ms,
                    None => false,
                };
                let stream_abort = if should_abort { ctrl.abort_active(true) } else { None };
                let probe_abort = cancel_probe(&mut ctrl.probe);
                let retry_wake = ctrl.retry_wake.take();
                (true, stream_abort, probe_abort, retry_wake, parked_wake, None)
            }
            PageEffect::ResyncAll => {
                ctrl.revision = ctrl.revision.wrapping_add(1);
                let stream_abort = ctrl.abort_active(true);
                let probe_abort = cancel_probe(&mut ctrl.probe);
                let retry_wake = ctrl.retry_wake.take();
                (true, stream_abort, probe_abort, retry_wake, parked_wake, None)
            }
            PageEffect::Probe => {
                let now = ClockSample::now();
                let connect_ms = CONNECT_TIMEOUT.as_millis() as u64;
                match &ctrl.active {
                    Some(ActiveStream::Connected { token, .. }) => {
                        let stream_token = *token;
                        let launch = if matches!(ctrl.probe, ProbeState::Idle) {
                            web_sys::AbortController::new().ok().map(|abort| {
                                ctrl.next_token = ctrl.next_token.wrapping_add(1);
                                let probe_id = ctrl.next_token;
                                ctrl.probe = ProbeState::InFlight { probe_id, stream_token, abort: abort.clone() };
                                ProbeLaunch {
                                    probe_id,
                                    server: ctrl.server.clone(),
                                    stream_token,
                                    start_activity_seq: ctrl.activity_seq,
                                    start_network_epoch: ctrl.network_epoch,
                                    abort,
                                }
                            })
                        } else {
                            None
                        };
                        (false, None, None, None, parked_wake, launch)
                    }
                    Some(ActiveStream::Connecting { started, .. }) if now.elapsed_ms_since(*started) >= connect_ms => {
                        ctrl.revision = ctrl.revision.wrapping_add(1);
                        let stream_abort = ctrl.abort_active(true);
                        let probe_abort = cancel_probe(&mut ctrl.probe);
                        let retry_wake = ctrl.retry_wake.take();
                        (true, stream_abort, probe_abort, retry_wake, parked_wake, None)
                    }
                    Some(ActiveStream::Connecting { .. }) => (false, None, None, None, parked_wake, None),
                    None => {
                        ctrl.revision = ctrl.revision.wrapping_add(1);
                        let retry_wake = ctrl.retry_wake.take();
                        (true, None, None, retry_wake, parked_wake, None)
                    }
                }
            }
        }
    };
    if notify_global_wake && wake_global {
        wake_reconnects();
    }
    if let Some(abort) = stream_abort {
        abort.abort();
    }
    if let Some(abort) = probe_abort {
        abort.abort();
    }
    if let Some(wake) = retry_wake {
        wake.call0(&JsValue::NULL).ok();
    }
    if let Some(wake) = parked_wake {
        wake.call0(&JsValue::NULL).ok();
    }
    if let Some(launch) = probe_launch {
        let c = Rc::clone(control);
        wasm_bindgen_futures::spawn_local(async move {
            run_probe(c, launch, ProbePolicy::Cached).await;
        });
    }
}

async fn run_probe(control: Rc<RefCell<PageControl>>, mut launch: ProbeLaunch, mut policy: ProbePolicy) {
    loop {
        let ok = super::probe_info_ok(&launch.server, PROBE_TIMEOUT, policy, &launch.abort).await;

        let next_step = {
            let mut ctrl = control.borrow_mut();
            let active_probe = matches!(
                ctrl.probe,
                ProbeState::InFlight { probe_id, .. } if probe_id == launch.probe_id
            );
            if !active_probe {
                return;
            }
            ctrl.probe = ProbeState::Idle;

            if !ctrl.active.as_ref().is_some_and(|a| a.token() == launch.stream_token) {
                return;
            }
            let sse_spoke = ctrl.activity_seq != launch.start_activity_seq;
            let net_changed = ctrl.network_epoch != launch.start_network_epoch;
            if sse_spoke || (ok && !net_changed) {
                return;
            }
            if ok && net_changed {
                // A newer network-tier change arrived while this probe was in flight and succeeded:
                // reprobe freshly against the latest network epoch instead of aborting a healthy stream.
                let Ok(abort) = web_sys::AbortController::new() else {
                    return;
                };
                ctrl.next_token = ctrl.next_token.wrapping_add(1);
                let probe_id = ctrl.next_token;
                ctrl.probe = ProbeState::InFlight { probe_id, stream_token: launch.stream_token, abort: abort.clone() };
                Ok(ProbeLaunch {
                    probe_id,
                    server: ctrl.server.clone(),
                    stream_token: launch.stream_token,
                    start_activity_seq: ctrl.activity_seq,
                    start_network_epoch: ctrl.network_epoch,
                    abort,
                })
            } else {
                ctrl.revision = ctrl.revision.wrapping_add(1);
                let stream_abort = ctrl.abort_active(true);
                let retry_wake = ctrl.retry_wake.take();
                Err((stream_abort, retry_wake))
            }
        };
        match next_step {
            Ok(next) => {
                launch = next;
                policy = ProbePolicy::Fresh;
            }
            Err((stream_abort, retry_wake)) => {
                wake_reconnects();
                if let Some(abort) = stream_abort {
                    abort.abort();
                }
                if let Some(wake) = retry_wake {
                    wake.call0(&JsValue::NULL).ok();
                }
                return;
            }
        }
    }
}

pub(super) fn is_parked(control: &Rc<RefCell<PageControl>>) -> bool {
    control.borrow().state.is_parked()
}

pub(super) fn is_closed(control: &Rc<RefCell<PageControl>>) -> bool {
    let ctrl = control.borrow();
    ctrl.state.is_closed() || ctrl.closed.load(Ordering::Acquire)
}

pub(super) fn page_revision(control: &Rc<RefCell<PageControl>>) -> u64 {
    control.borrow().revision
}

struct DocListeners {
    document: web_sys::Document,
    on_visibility: Closure<dyn FnMut()>,
    on_freeze: Closure<dyn FnMut()>,
    on_resume: Closure<dyn FnMut()>,
}

/// Registers `pagehide`, `pageshow` (`persisted`), `online`, `offline`, `visibilitychange`,
/// `document` `freeze`/`resume`, and optional `navigator.connection` `change` listeners, removing
/// all of them automatically when the event-stream task exits.
pub(super) struct PageListeners {
    control: Rc<RefCell<PageControl>>,
    window: web_sys::Window,
    on_pagehide: Closure<dyn FnMut()>,
    on_pageshow: Closure<dyn FnMut(web_sys::PageTransitionEvent)>,
    on_online: Closure<dyn FnMut()>,
    on_offline: Closure<dyn FnMut()>,
    doc: Option<DocListeners>,
    connection: Option<(web_sys::EventTarget, Closure<dyn FnMut()>)>,
}

impl PageListeners {
    pub(super) fn attach(control: &Rc<RefCell<PageControl>>) -> Option<Self> {
        let window = web_sys::window()?;
        let document = window.document();
        let loopback = control.borrow().loopback;

        let on_pagehide = {
            let c = Rc::clone(control);
            Closure::<dyn FnMut()>::new(move || apply_page_event(&c, PageEvent::PageHide))
        };
        let on_pageshow = {
            let c = Rc::clone(control);
            let win = window.clone();
            let doc = document.clone();
            Closure::<dyn FnMut(web_sys::PageTransitionEvent)>::new(move |ev: web_sys::PageTransitionEvent| {
                let visible = doc.as_ref().is_none_or(|d| !d.hidden());
                let online = is_window_online(&win, loopback);
                apply_page_event(&c, PageEvent::PageShow { persisted: ev.persisted(), visible, online, now: ClockSample::now() });
            })
        };
        let on_online = {
            let c = Rc::clone(control);
            Closure::<dyn FnMut()>::new(move || apply_page_event(&c, PageEvent::Online { now: ClockSample::now() }))
        };
        let on_offline = {
            let c = Rc::clone(control);
            Closure::<dyn FnMut()>::new(move || {
                if !loopback {
                    apply_page_event(&c, PageEvent::Offline);
                }
            })
        };
        window.add_event_listener_with_callback("pagehide", on_pagehide.as_ref().unchecked_ref()).ok();
        window.add_event_listener_with_callback("pageshow", on_pageshow.as_ref().unchecked_ref()).ok();
        window.add_event_listener_with_callback("online", on_online.as_ref().unchecked_ref()).ok();
        window.add_event_listener_with_callback("offline", on_offline.as_ref().unchecked_ref()).ok();

        let doc = document.map(|document| {
            let on_visibility = {
                let c = Rc::clone(control);
                let win = window.clone();
                let d = document.clone();
                Closure::<dyn FnMut()>::new(move || {
                    apply_page_event(
                        &c,
                        PageEvent::VisibilityChanged {
                            visible: !d.hidden(),
                            online: is_window_online(&win, loopback),
                            now: ClockSample::now(),
                        },
                    );
                })
            };
            let on_freeze = {
                let c = Rc::clone(control);
                Closure::<dyn FnMut()>::new(move || apply_page_event(&c, PageEvent::Freeze))
            };
            let on_resume = {
                let c = Rc::clone(control);
                let win = window.clone();
                let d = document.clone();
                Closure::<dyn FnMut()>::new(move || {
                    apply_page_event(
                        &c,
                        PageEvent::Resume {
                            visible: !d.hidden(),
                            online: is_window_online(&win, loopback),
                            now: ClockSample::now(),
                        },
                    );
                })
            };
            document.add_event_listener_with_callback("visibilitychange", on_visibility.as_ref().unchecked_ref()).ok();
            document.add_event_listener_with_callback("freeze", on_freeze.as_ref().unchecked_ref()).ok();
            document.add_event_listener_with_callback("resume", on_resume.as_ref().unchecked_ref()).ok();
            DocListeners { document, on_visibility, on_freeze, on_resume }
        });

        // `navigator.connection` (Network Information API) is absent on Safari/WebKit; probe via
        // `js_sys::Reflect` and downcast to `EventTarget` so unsupported engines never throw.
        // Snapshot `(online, type, effectiveType)` so Chromium's periodic `rtt`/`downlink`
        // `NetworkQualityEstimator` jitter over Tailscale never fires spurious probes or drops.
        let connection = js_sys::Reflect::get(&window.navigator(), &"connection".into())
            .ok()
            .filter(|v| !v.is_null() && !v.is_undefined())
            .and_then(|conn| conn.dyn_into::<web_sys::EventTarget>().ok())
            .and_then(|target| {
                let c = Rc::clone(control);
                let win = window.clone();
                let tgt = target.clone();
                let mut last = ConnectionSnapshot::read(&tgt, &win, loopback);
                let cb = Closure::<dyn FnMut()>::new(move || {
                    let next = ConnectionSnapshot::read(&tgt, &win, loopback);
                    if next == last {
                        return;
                    }
                    let online = next.online;
                    last = next;
                    apply_page_event(&c, PageEvent::NetworkChange { online, now: ClockSample::now() });
                });
                target.add_event_listener_with_callback("change", cb.as_ref().unchecked_ref()).ok().map(|()| (target, cb))
            });

        Some(Self { control: Rc::clone(control), window, on_pagehide, on_pageshow, on_online, on_offline, doc, connection })
    }
}

impl Drop for PageListeners {
    fn drop(&mut self) {
        self.window.remove_event_listener_with_callback("pagehide", self.on_pagehide.as_ref().unchecked_ref()).ok();
        self.window.remove_event_listener_with_callback("pageshow", self.on_pageshow.as_ref().unchecked_ref()).ok();
        self.window.remove_event_listener_with_callback("online", self.on_online.as_ref().unchecked_ref()).ok();
        self.window.remove_event_listener_with_callback("offline", self.on_offline.as_ref().unchecked_ref()).ok();
        if let Some(doc) = &self.doc {
            doc.document.remove_event_listener_with_callback("visibilitychange", doc.on_visibility.as_ref().unchecked_ref()).ok();
            doc.document.remove_event_listener_with_callback("freeze", doc.on_freeze.as_ref().unchecked_ref()).ok();
            doc.document.remove_event_listener_with_callback("resume", doc.on_resume.as_ref().unchecked_ref()).ok();
        }
        if let Some((target, cb)) = &self.connection {
            target.remove_event_listener_with_callback("change", cb.as_ref().unchecked_ref()).ok();
        }
        let probe_abort = cancel_probe(&mut self.control.borrow_mut().probe);
        if let Some(abort) = probe_abort {
            abort.abort();
        }
    }
}

/// Ensures `reader.cancel()` (if acquired) and `abort.abort()` run on every exit path of `events`.
pub(super) struct StreamGuard {
    abort: web_sys::AbortController,
    reader: Option<web_sys::ReadableStreamDefaultReader>,
    control: Rc<RefCell<PageControl>>,
    token: u64,
}

/// Snapshot of `navigator.connection` fields indicating an interface or quality-tier transition,
/// ignoring pure `rtt`/`downlink` jitter from Chromium's `NetworkQualityEstimator`.
#[derive(Clone, PartialEq, Eq)]
struct ConnectionSnapshot {
    online: bool,
    kind: Option<String>,
    effective_type: Option<String>,
}

impl ConnectionSnapshot {
    fn read(target: &web_sys::EventTarget, window: &web_sys::Window, loopback: bool) -> Self {
        let prop = |key: &str| js_sys::Reflect::get(target, &JsValue::from_str(key)).ok().and_then(|v| v.as_string());
        Self {
            online: is_window_online(window, loopback),
            kind: prop("type"),
            effective_type: prop("effectiveType"),
        }
    }
}

impl StreamGuard {
    pub(super) fn new(abort: web_sys::AbortController, control: &Rc<RefCell<PageControl>>) -> Self {
        let token = {
            let mut ctrl = control.borrow_mut();
            ctrl.next_token = ctrl.next_token.wrapping_add(1);
            let token = ctrl.next_token;
            ctrl.last_abort = LastAbort::None;
            ctrl.active = Some(ActiveStream::Connecting { token, abort: abort.clone(), started: ClockSample::now() });
            token
        };
        Self { abort, reader: None, control: Rc::clone(control), token }
    }

    pub(super) fn set_reader(&mut self, reader: web_sys::ReadableStreamDefaultReader) {
        self.reader = Some(reader);
    }

    pub(super) fn mark_connected(&self) {
        let mut ctrl = self.control.borrow_mut();
        if matches!(ctrl.active.as_ref(), Some(ActiveStream::Connecting { token, .. }) if *token == self.token) {
            ctrl.active = Some(ActiveStream::Connected { token: self.token, abort: self.abort.clone() });
        }
    }

    pub(super) fn was_resync_aborted(&self) -> bool {
        matches!(self.control.borrow().last_abort, LastAbort::Resync { token } if token == self.token)
    }

    pub(super) fn abort(&self) -> &web_sys::AbortController {
        &self.abort
    }

    pub(super) fn reader(&self) -> Option<&web_sys::ReadableStreamDefaultReader> {
        self.reader.as_ref()
    }
}

impl Drop for StreamGuard {
    fn drop(&mut self) {
        let probe_abort = {
            let mut ctrl = self.control.borrow_mut();
            if ctrl.active.as_ref().is_some_and(|a| a.token() == self.token) {
                ctrl.active = None;
            }
            if matches!(ctrl.probe, ProbeState::InFlight { stream_token, .. } if stream_token == self.token) {
                cancel_probe(&mut ctrl.probe)
            } else {
                None
            }
        };
        if let Some(abort) = probe_abort {
            abort.abort();
        }
        if let Some(reader) = self.reader.take() {
            let cancel = reader.cancel();
            wasm_bindgen_futures::spawn_local(async move {
                JsFuture::from(cancel).await.ok();
            });
        }
        self.abort.abort();
    }
}

pub(super) async fn wait_until_resumed(control: &Rc<RefCell<PageControl>>) {
    while is_parked(control) && !is_closed(control) {
        let promise = js_sys::Promise::new(&mut |resolve, _| {
            let immediate = {
                let mut ctrl = control.borrow_mut();
                if ctrl.closed.load(Ordering::Acquire) {
                    Some(resolve)
                } else {
                    ctrl.state.set_parked_wake(resolve).err()
                }
            };
            if let Some(resolve) = immediate {
                resolve.call0(&JsValue::NULL).ok();
            }
        });
        JsFuture::from(promise).await.ok();
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum WaitOutcome {
    Elapsed,
    Interrupted,
}

/// Sleeps up to `delay_ms` using one browser `setTimeout` raced against an event-driven wake
/// promise (zero periodic polling wakeups), returning immediately on `wake_reconnects()`, page
/// lifecycle resyncs, suspension, or hub shutdown.
pub(super) async fn wait_retry(
    control: &Rc<RefCell<PageControl>>,
    delay_ms: u64,
    generation: u64,
    revision: u64,
) -> WaitOutcome {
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
        let immediate = {
            let mut ctrl = control.borrow_mut();
            if current_retry_generation() != generation
                || ctrl.revision != revision
                || ctrl.state.is_parked()
                || ctrl.state.is_closed()
                || ctrl.closed.load(Ordering::Acquire)
            {
                Some(resolve)
            } else {
                ctrl.retry_wake = Some(resolve);
                None
            }
        };
        if let Some(resolve) = immediate {
            resolve.call0(&JsValue::NULL).ok();
        }
    });

    let raced = js_sys::Promise::race(&js_sys::Array::of2(&timer, &wake_promise));
    let answer = JsFuture::from(raced).await;
    control.borrow_mut().retry_wake = None;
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
}
