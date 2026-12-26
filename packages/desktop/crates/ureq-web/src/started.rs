//! Prefetch retention for browser GET requests started ahead of task work.
//!
//! Tracks GETs begun by [`start_get`] and pre-module page prefetches adopted from
//! `window.opencodeStarted`, expiring and aborting unconsumed entries after `STARTED_KEEP` so slow
//! cold boots avoid eviction cascades while abandoned reads never leak sockets.

use std::cell::{Cell, RefCell};
use std::time::Duration;

use rune_core::time::Instant;
use wasm_bindgen::closure::Closure;
use wasm_bindgen::{JsCast, JsValue};

use crate::limits::{default_body_limit, is_message_url, js_limit_arg};

#[wasm_bindgen::prelude::wasm_bindgen]
extern "C" {
    /// Prefetch entry (`{ promise, done }`, plus `{ auth, controller }` on `boot.js` entries).
    pub(crate) type StartedEntry;

    #[wasm_bindgen(structural, method, getter)]
    pub(crate) fn done(this: &StartedEntry) -> JsValue;

    #[wasm_bindgen(structural, method, getter)]
    pub(crate) fn promise(this: &StartedEntry) -> js_sys::Promise;

    #[wasm_bindgen(structural, method, getter)]
    fn auth(this: &StartedEntry) -> Option<String>;

    #[wasm_bindgen(structural, method, getter)]
    fn controller(this: &StartedEntry) -> JsValue;
}

#[wasm_bindgen::prelude::wasm_bindgen]
extern "C" {
    type StartedWindow;

    #[wasm_bindgen(structural, method, getter, js_name = "opencodeStarted")]
    fn opencode_started(this: &StartedWindow) -> JsValue;

    #[wasm_bindgen(structural, method, setter, js_name = "opencodeStarted")]
    fn set_opencode_started(this: &StartedWindow, value: &JsValue);
}

/// A GET [`start_get`] began, for the next GET of `url` with `auth` from task work to take up.
/// `entry` is `{ promise, done }`: the promise resolves to `{ status, headers, body, exceeded,
/// limit }` once the whole answer is in, and `done` then holds it, so a later read takes it
/// without waiting (the page's first reads, asked before the module loaded, are usually in before
/// its first frame).
pub(crate) struct Started {
    url: String,
    /// Its `Authorization`, empty for none.
    auth: String,
    at: Instant,
    limit: u64,
    pub(crate) entry: StartedEntry,
    pub(crate) abort: Option<web_sys::AbortController>,
}

impl Started {
    fn is_done(&self) -> bool {
        self.entry.done().is_object()
    }
}

/// Drops expired prefetch entries (past `STARTED_KEEP`), aborting any still-in-flight request so
/// hung sockets never leak. Within `STARTED_KEEP`, neither settled `done` entries nor still-in-flight
/// entries are evicted during boot.
fn prune_expired(started: &mut Vec<Started>) {
    started.retain(|s| {
        if s.at.elapsed() < STARTED_KEEP {
            return true;
        }
        if !s.is_done()
            && let Some(abort) = &s.abort
        {
            abort.abort();
        }
        false
    });
}

thread_local! {
    static STARTED: RefCell<Vec<Started>> = const { RefCell::new(Vec::new()) };
    static SWEEP_ARMED: Cell<bool> = const { Cell::new(false) };
}

/// How long a started GET waits to be taken up before it's dropped, so slow cold boots never
/// trigger prefetch eviction cascades while stale unconsumed reads still expire cleanly.
const STARTED_KEEP: Duration = Duration::from_secs(60);

/// Arms a single `setTimeout` sweep so abandoned `STARTED` entries expire and abort cleanly at
/// `STARTED_KEEP` (`60 s`) even when no further GET calls arrive.
fn arm_sweep_after(window: &web_sys::Window, delay: Duration) {
    if SWEEP_ARMED.replace(true) {
        return;
    }
    let ms = delay.as_millis().min(i32::MAX as u128) as i32;
    let callback = Closure::once(move || {
        SWEEP_ARMED.set(false);
        let remaining = STARTED.with_borrow_mut(|started| {
            prune_expired(started);
            started.iter().map(|s| STARTED_KEEP.saturating_sub(s.at.elapsed())).min()
        });
        if let (Some(wait), Some(window)) = (remaining, web_sys::window()) {
            arm_sweep_after(&window, wait.max(Duration::from_millis(50)));
        }
    });
    if window
        .set_timeout_with_callback_and_timeout_and_arguments_0(callback.as_ref().unchecked_ref(), ms)
        .is_ok()
    {
        drop(callback.into_js_value());
    } else {
        SWEEP_ARMED.set(false);
    }
}

/// Starts a GET of `url` now with the headers its request will send: the browser makes it while
/// the page does other work, and the next GET of `url` from task work takes its answer instead of
/// asking again (several started at once are answered at once). Not again while one for `url`
/// waits to be taken up. The first call also takes over what the page asked before the module
/// loaded (`window.opencodeStarted`, a `Map` of URL to `{ auth, controller, promise, done }`).
pub fn start_get(url: &str, headers: &[(&str, &str)]) {
    let Some(window) = web_sys::window() else { return };
    let auth = authorization(headers).to_owned();
    let limit = default_body_limit(url);
    let has_entries = STARTED.with_borrow_mut(|started| {
        started.extend(page_started(&window));
        prune_expired(started);
        if !started.iter().any(|s| s.url == url && s.auth == auth) {
            let abort = web_sys::AbortController::new().ok();
            let signal = abort.as_ref().map(web_sys::AbortController::signal);
            if let Ok(entry) = super::start_fetch_entry(url, headers, signal.as_ref(), js_limit_arg(limit)) {
                started.push(Started {
                    url: url.to_owned(),
                    auth,
                    at: Instant::now(),
                    limit,
                    entry,
                    abort,
                });
            }
        }
        !started.is_empty()
    });
    if has_entries {
        arm_sweep_after(&window, STARTED_KEEP);
    }
}

/// What the page started before the module loaded, taken out of the page with a fresh retention
/// clock (`at = Instant::now()`) and each entry's per-request `AbortController`.
fn page_started(window: &web_sys::Window) -> Vec<Started> {
    let started_window = window.unchecked_ref::<StartedWindow>();
    let Ok(map) = started_window.opencode_started().dyn_into::<js_sys::Map>() else { return Vec::new() };
    started_window.set_opencode_started(&JsValue::UNDEFINED);
    let now = Instant::now();
    let mut out = Vec::new();
    map.for_each(&mut |raw_entry, url| {
        if !raw_entry.is_object() {
            return;
        }
        let entry: StartedEntry = raw_entry.unchecked_into();
        let (Some(url), Some(auth)) = (url.as_string(), entry.auth()) else { return };
        let abort = entry.controller().dyn_into::<web_sys::AbortController>().ok();
        let limit = default_body_limit(&url);
        out.push(Started { url, auth, at: now, limit, entry, abort });
    });
    out
}

fn authorization<'a>(headers: &[(&str, &'a str)]) -> &'a str {
    headers.iter().find(|(k, _)| k.eq_ignore_ascii_case("authorization")).map_or("", |(_, v)| *v)
}

/// Drops unsettled non-message GETs [`start_get`] began and aborts their controllers so hung
/// sockets close immediately, while keeping already-settled responses and prefetched `/message`
/// reads intact across boot retries.
pub fn forget_started() {
    STARTED.with_borrow_mut(|started| {
        started.retain(|s| {
            if s.is_done() || is_message_url(&s.url) {
                return true;
            }
            if let Some(abort) = &s.abort {
                abort.abort();
            }
            false
        });
    });
}

/// Pops any started GET of `url` matching `headers`'s authorization and aborts its controller if
/// it has not settled yet.
pub fn drop_started(url: &str, headers: &[(&str, &str)]) {
    let auth = authorization(headers);
    let window = web_sys::window();
    let (removed, has_entries) = STARTED.with_borrow_mut(|started| {
        if let Some(window) = &window {
            started.extend(page_started(window));
        }
        prune_expired(started);
        let mut removed = Vec::new();
        let mut i = 0;
        while i < started.len() {
            if started[i].url == url && started[i].auth == auth {
                removed.push(started.swap_remove(i));
            } else {
                i += 1;
            }
        }
        (removed, !started.is_empty())
    });
    for entry in removed {
        if !entry.is_done()
            && let Some(abort) = &entry.abort
        {
            abort.abort();
        }
    }
    if has_entries
        && let Some(window) = &window
    {
        arm_sweep_after(window, STARTED_KEEP);
    }
}

/// Whether every GET of `urls` with `headers` was started and has its whole answer in: a read of
/// each then resolves on poll #1 without suspending.
pub fn started_in(urls: &[String], headers: &[(&str, &str)]) -> bool {
    let Some(window) = web_sys::window() else { return false };
    let auth = authorization(headers);
    let (ready, has_entries) = STARTED.with_borrow_mut(|started| {
        started.extend(page_started(&window));
        prune_expired(started);
        let ready = urls.iter().all(|url| started.iter().any(|s| s.url == *url && s.auth == auth && s.at.elapsed() < STARTED_KEEP && s.is_done()));
        (ready, !started.is_empty())
    });
    if has_entries {
        arm_sweep_after(&window, STARTED_KEEP);
    }
    ready
}

/// The started GET of `url`, taken up when its body cap covers `requested_limit`.
pub(crate) fn take_started(url: &str, headers: &[(&str, &str)], requested_limit: u64) -> Option<Started> {
    let auth = authorization(headers);
    let window = web_sys::window();
    let (taken, has_entries) = STARTED.with_borrow_mut(|started| {
        if let Some(window) = &window {
            started.extend(page_started(window));
        }
        prune_expired(started);
        let taken = started
            .iter()
            .position(|s| s.url == url && s.auth == auth && s.limit >= requested_limit)
            .map(|i| started.swap_remove(i));
        (taken, !started.is_empty())
    });
    if has_entries
        && let Some(window) = &window
    {
        arm_sweep_after(window, STARTED_KEEP);
    }
    taken
}
