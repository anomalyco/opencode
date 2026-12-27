//! Shared helpers for lazy WebAssembly code-splitting surface boundaries (`#[rune::split]`).

#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
pub(crate) mod hook_driver;

use std::collections::VecDeque;
#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Weak;
#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
use std::sync::{Arc, Mutex};

use opencode_i18n::t;
#[cfg(target_arch = "wasm32")]
use opencode_kit::async_task::spawn_async;
use opencode_kit::servers::ServerKey;
#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
use opencode_ui::virtual_key::with_prefixed_key;
#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
use rune::lazy::{LazyError, LazyState};
#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
use rune::split::{SplitError, SplitSlot};
#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
use rune::tracked::Paused;
#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
use rune::{El, Waker, col, el, row, text};
use rune::{PointerButton, Tx};
#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
use rune_kit::ButtonVariant;
#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
use session_view::palette::Pal;
#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
use crate::jobs::Apply;
#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
use crate::palette::kit;
use crate::surfaces::browser::links::{LinkOpen, LinkSource};
#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
use crate::widgets;
use crate::{App, Route, Source};

/// Maximum queued actions retained per split slot while its Wasm chunk downloads.
pub(crate) const MAX_PENDING_ACTIONS: usize = 32;

/// Explicit coordination phase for loading and initializing a split Wasm chunk.
#[derive(Clone, Copy, Default, PartialEq, Eq)]
pub(crate) enum LoadPhase {
    #[default]
    Idle,
    /// Load requested by a caller; `retry` is consumed once when transitioning out of `Failed`.
    Requested { retry: bool },
    /// Module fetched and `init_state` has populated its state slots.
    Initialized,
    /// Latest load settled permanently failed (retryable only via explicit Retry or fresh user action).
    #[cfg_attr(not(all(target_arch = "wasm32", rune_wasm_split)), allow(dead_code))]
    Failed { stale: bool },
}

impl LoadPhase {
    #[inline]
    pub(crate) const fn is_requested(self) -> bool {
        matches!(self, Self::Requested { .. })
    }

    #[inline]
    pub(crate) const fn is_failed(self) -> bool {
        matches!(self, Self::Failed { .. })
    }
}

/// Returns `true` when `slot` is in `LazyState::Failed` and `true` in `stale` if `SplitError::Stale`.
#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
#[inline]
pub(crate) fn slot_failed_stale<T>(slot: &SplitSlot<T>) -> Option<bool> {
    match slot.state() {
        LazyState::Failed(err) => Some(matches!(err, LazyError::Load(SplitError::Stale { .. }))),
        _ => None,
    }
}

/// Captures server, connection generation, route, session, directory, and navigation index at
/// action enqueue time so deferred split replay never leaks into a different session or server.
#[derive(Clone)]
pub(crate) struct ActionOrigin {
    pub(crate) server: Option<ServerKey>,
    base: Option<String>,
    token: Weak<()>,
    route: Route,
    pub(crate) session: Option<String>,
    directory: Option<String>,
    target_session: Option<String>,
    target_known: bool,
    target_directory: Option<String>,
    nav_index: usize,
}

impl ActionOrigin {
    pub(crate) fn capture(app: &App) -> Self {
        Self::capture_for_session(app, None)
    }

    pub(crate) fn capture_for_session(app: &App, target_sid: Option<&str>) -> Self {
        let base = match rune::Tracked::untracked(&app.source) {
            Source::Live { server, .. } => Some(server.base.clone()),
            Source::Fixture => None,
        };
        let server = base.is_some().then(|| app.checkout.active_untracked().clone());
        let route = rune::Tracked::untracked(&app.route).clone();
        let session = match &route {
            Route::Session { id, .. } => Some(id.clone()),
            _ => None,
        };
        let dir_of = |sid: &str| {
            app.session_untracked(sid)
                .map(|i| i.directory.as_str().to_owned())
                .filter(|d| !d.is_empty())
        };
        let directory = session.as_deref().and_then(dir_of);
        let target_known = target_sid.is_some_and(|sid| app.session_untracked(sid).is_some());
        let target_directory = target_sid.and_then(dir_of);
        Self {
            server,
            base,
            token: app.server_jobs_token(),
            route,
            session,
            directory,
            target_session: target_sid.map(str::to_owned),
            target_known,
            target_directory,
            nav_index: app.nav.index(),
        }
    }

    /// True while the originating server checkout and live connection generation match `app`.
    pub(crate) fn matches_server(&self, app: &App) -> bool {
        if self.token.upgrade().is_none() {
            return false;
        }
        let cur_base = match rune::Tracked::untracked(&app.source) {
            Source::Live { server, .. } => Some(server.base.as_str()),
            Source::Fixture => None,
        };
        if cur_base.map(|s| s.trim_end_matches('/')) != self.base.as_deref().map(|s| s.trim_end_matches('/')) {
            return false;
        }
        match &self.server {
            Some(key) => {
                crate::servers::runtime::same_peer_key(key, app.checkout.active_untracked())
                    && !matches!(
                        rune::Tracked::untracked(&app.route),
                        Route::Session { server, .. } if !crate::servers::runtime::same_peer_key(server, key)
                    )
            }
            None => true,
        }
    }

    fn matches_session_dir(&self, app: &App, sid: &str) -> bool {
        let (known, orig_dir) = if self.target_session.as_deref() == Some(sid) {
            (self.target_known, self.target_directory.as_deref())
        } else if self.session.as_deref() == Some(sid) {
            (self.directory.is_some(), self.directory.as_deref())
        } else {
            (false, None)
        };
        if let Some(dir) = orig_dir {
            return app.session_untracked(sid).is_some_and(|i| i.directory.as_str() == dir);
        }
        if known {
            return app.session_untracked(sid).is_some();
        }
        true
    }

    /// True while `self`'s server checkout (active or temporarily checked out) still matches
    /// `self`'s connection generation, base URL, and server key, without requiring `app.route` to
    /// point at that server.
    pub(crate) fn matches_checked_out_server(&self, app: &App) -> bool {
        if self.token.upgrade().is_none() || !Weak::ptr_eq(&self.token, &app.server_jobs_token()) {
            return false;
        }
        let cur_base = match rune::Tracked::untracked(&app.source) {
            Source::Live { server, .. } => Some(server.base.as_str()),
            Source::Fixture => None,
        };
        if cur_base.map(|s| s.trim_end_matches('/')) != self.base.as_deref().map(|s| s.trim_end_matches('/')) {
            return false;
        }
        match &self.server {
            Some(key) => crate::servers::runtime::same_peer_key(key, app.checkout.active_untracked()),
            None => true,
        }
    }

    /// True when `matches_server` holds and an explicitly targeted session `sid` (even if not
    /// currently foreground) still exists and has not moved directories.
    pub(crate) fn matches_target_session(&self, app: &App, sid: &str) -> bool {
        self.matches_server(app) && self.matches_session_dir(app, sid)
    }

    /// Temporarily checks out `self`'s server if parked, verifies the server and target session
    /// are still valid, and runs `f(app)` on that checkout.
    pub(crate) fn run_on_target_session<R>(
        &self,
        app: &mut App,
        sid: &str,
        f: impl FnOnce(&mut App) -> R,
    ) -> Option<R> {
        self.token.upgrade()?;
        match &self.server {
            Some(key) => crate::servers::runtime::with_resolved_server_no_snap(app, key, |s| {
                (self.matches_checked_out_server(s) && self.matches_session_dir(s, sid)).then(|| f(s))
            })
            .flatten(),
            None => (self.matches_checked_out_server(app) && self.matches_session_dir(app, sid)).then(|| f(app)),
        }
    }

    /// True while `self`'s originating server checkout is still alive (active or parked).
    pub(crate) fn is_server_alive(&self, app: &App) -> bool {
        self.token.upgrade().is_some()
            && match &self.server {
                Some(key) => {
                    crate::servers::runtime::same_peer_key(key, app.checkout.active_untracked())
                        || app.checkout.resolve_server(key).is_some()
                }
                None => self.matches_server(app),
            }
    }

    /// True when the user is still on the exact same server, route, session, directory, and navigation step.
    pub(crate) fn matches_foreground(&self, app: &App) -> bool {
        if !self.matches_server(app) || app.settings_open() || app.nav.index() != self.nav_index {
            return false;
        }
        if rune::Tracked::untracked(&app.route) != &self.route {
            return false;
        }
        if let (Some(sid), Some(orig_dir)) = (self.session.as_deref(), self.directory.as_deref()) {
            return app.session_untracked(sid).is_some_and(|i| i.directory.as_str() == orig_dir);
        }
        true
    }

    /// True while the originating server checkout's live token has not been dropped.
    #[inline]
    #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
    pub(crate) fn token_alive(&self) -> bool {
        self.token.upgrade().is_some()
    }

    /// True when this origin belongs to `key` (or its server token has already expired).
    pub(crate) fn belongs_to_server(&self, key: &ServerKey) -> bool {
        self.token.upgrade().is_none()
            || self.server.as_ref().is_some_and(|k| crate::servers::runtime::same_peer_key(k, key))
    }
}

/// Pushes `action` onto a bounded `VecDeque`, returning any evicted oldest entry.
pub(crate) fn push_bounded<T>(queue: &mut VecDeque<T>, action: T) -> Option<T> {
    let evicted = (queue.len() >= MAX_PENDING_ACTIONS).then(|| queue.pop_front()).flatten();
    queue.push_back(action);
    evicted
}

/// Handles raw UNC refusal, middle-clicks, and direct `http(s)`/`mailto` links synchronously
/// without downloading `workspace_code`, preserving the original pointer button and modifiers.
/// Returns `true` when the link was fully handled.
pub(crate) fn try_handle_immediate_link(
    s: &mut App,
    sid: Option<&str>,
    href: &str,
    from_file: bool,
    tx: &mut Tx,
) -> bool {
    if browser_policy::is_raw_unc_href(href) {
        crate::status_toast::say(s, t!("rune.files.link.outside").to_owned(), href.trim().to_owned());
        return true;
    }
    let is_web = ["http:", "https:", "mailto:"]
        .iter()
        .any(|p| href.get(..p.len()).is_some_and(|h| h.eq_ignore_ascii_case(p)));
    if tx.button() == PointerButton::Middle {
        if is_web {
            s.route_web_or_app_link(sid, href, LinkSource::Chat, LinkOpen::Click, tx);
        }
        return true;
    }
    if is_web && !href.starts_with(opencode_ui::style::CODE_LINK) {
        if crate::plugin_host::open_link(s, href, tx) {
            return true;
        }
        let source = if from_file { LinkSource::FileViewer } else { LinkSource::Chat };
        s.route_web_or_app_link(sid, href, source, LinkOpen::Click, tx);
        return true;
    }
    false
}

/// Cancels pending foreground surface opens when navigating to another route.
pub(crate) fn on_navigation(s: &mut App) {
    crate::files::split::cancel_foreground_for_navigation(s);
    crate::terminal::split::cancel_pending_opens(s, "Terminal request cancelled: navigated away");
}

/// Cancels pending surface opens targeting the previous server when switching checkouts.
pub(crate) fn on_server_switch(s: &mut App) {
    crate::files::split::prune_stale_pending(s);
    crate::terminal::split::cancel_pending_opens(s, "Terminal request cancelled: server changed");
}

/// Cancels pending surface actions tied to a removed or torn-down server.
pub(crate) fn cancel_for_server(s: &mut App, key: &ServerKey) {
    crate::files::split::cancel_for_server(s, key);
    crate::terminal::split::cancel_for_server(s, key, "Terminal request cancelled: server removed");
}

/// Displays a concise status toast when an explicit user action fails to load a split chunk.
#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
pub(crate) fn toast_load_failure(s: &mut App, surface: &str, stale: bool) {
    if stale {
        crate::status_toast::fail(
            s,
            "A new version is available".to_owned(),
            format!("Reload the page to open {surface} with the latest build."),
        );
    } else {
        crate::status_toast::fail(
            s,
            format!("Couldn't load {surface}"),
            "Check your connection and try again.".to_owned(),
        );
    }
}

#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
pub(crate) fn wake_app(s: &App) {
    if let Some(waker) = rune::Tracked::untracked(&s.waker).as_ref() {
        waker();
    }
}

/// Generation-guarded `setTimeout` deadline gate shared by lazy split loaders so duplicate
/// backoff/timeout polls coalesce and failed timer arms retry once past due.
#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
#[derive(Default)]
pub(crate) struct WakeGate {
    next_gen: AtomicU64,
    armed_gen: AtomicU64,
    bits: AtomicU64,
    failed: AtomicBool,
}

#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
impl WakeGate {
    pub(crate) fn arm(&self, bits: u64, now_past_due: bool) -> Option<u64> {
        let same = self.bits.load(Ordering::Acquire) == bits;
        if same
            && (self.armed_gen.load(Ordering::Acquire) != 0
                || (self.failed.load(Ordering::Acquire) && !now_past_due))
        {
            return None;
        }
        let mut id = self.next_gen.fetch_add(1, Ordering::Relaxed).wrapping_add(1);
        if id == 0 {
            id = self.next_gen.fetch_add(1, Ordering::Relaxed).wrapping_add(1);
        }
        self.bits.store(bits, Ordering::Release);
        self.failed.store(false, Ordering::Release);
        self.armed_gen.store(id, Ordering::Release);
        Some(id)
    }

    pub(crate) fn mark_failed(&self, id: u64) {
        if self.take_fired(id) {
            self.failed.store(true, Ordering::Release);
        }
    }

    pub(crate) fn disarm(&self) {
        self.armed_gen.store(0, Ordering::Release);
        self.failed.store(false, Ordering::Release);
    }

    pub(crate) fn take_fired(&self, id: u64) -> bool {
        self.armed_gen.compare_exchange(id, 0, Ordering::AcqRel, Ordering::Acquire).is_ok()
    }
}

/// Builds a coalesced `App::deliverer()` waker that schedules `on_poll` without subscribing the
/// calling reactive scope to `s.waker`.
#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
pub(crate) fn build_poll_waker(s: &App, on_poll: fn(&mut App, &mut Tx) -> bool) -> Waker {
    let queued = Arc::new(AtomicBool::new(false));
    let deliver = {
        let _paused = Paused::new();
        Mutex::new(s.deliverer())
    };
    Arc::new(move || {
        if queued.swap(true, Ordering::AcqRel) {
            return;
        }
        let clear = Arc::clone(&queued);
        let job: Apply = Box::new(move |app: &mut App, tx: &mut Tx| {
            clear.store(false, Ordering::Release);
            let _polled = on_poll(app, tx);
        });
        match deliver.lock() {
            Ok(send) => send(job),
            Err(poisoned) => (poisoned.into_inner())(job),
        }
    })
}

/// Arms (or disarms when `due` is `None`/non-finite) a gated `window.setTimeout` fallback that
/// invokes `schedule` once `due` arrives.
#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
pub(crate) fn arm_deadline(gate: &Arc<WakeGate>, schedule: &Waker, due: Option<f64>, now: f64) {
    let Some(due) = due.filter(|d| d.is_finite()) else {
        gate.disarm();
        return;
    };
    if !now.is_finite() {
        return;
    }
    let Some(window) = web_sys::window() else { return };
    let Some(id) = gate.arm(due.to_bits(), now >= due) else { return };
    let (gate_clone, schedule) = (Arc::clone(gate), Arc::clone(schedule));
    let delay_ms = ((due - now).max(0.0) * 1000.0).ceil().clamp(1.0, 300_000.0);
    let mut scheduled = false;
    let promise = js_sys::Promise::new(&mut |resolve, _| {
        if let Ok(val) = js_sys::Reflect::get(&window, &wasm_bindgen::JsValue::from_str("setTimeout"))
            && let Ok(func) = wasm_bindgen::JsCast::dyn_into::<js_sys::Function>(val)
            && func.call2(&window, &resolve, &wasm_bindgen::JsValue::from_f64(delay_ms)).is_ok()
        {
            scheduled = true;
            return;
        }
        let _resolved = resolve.call0(&wasm_bindgen::JsValue::UNDEFINED);
    });
    if !scheduled {
        gate.mark_failed(id);
        return;
    }
    if spawn_async("split-deadline", async move {
        let _waited = wasm_bindgen_futures::JsFuture::from(promise).await;
        if gate_clone.take_fired(id) {
            schedule();
        }
    })
    .is_err()
    {
        gate.mark_failed(id);
    }
}

#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
#[inline]
pub(crate) fn skeleton_bar(p: &Pal, w: f32, h: f32, alpha: f32) -> El {
    el().w(w).h(h).radius(4.0).fill(p.border_muted.alpha(alpha))
}

/// Clean themed `oc-2` loading skeleton filling a side/bottom panel while a split chunk downloads.
#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
pub(crate) fn loading_pane(p: &Pal, key: &str, compact: bool) -> El {
    let mut body = col()
        .key(key)
        .w_full()
        .h_full()
        .grow(1.0)
        .shrink()
        .min_h(0.0)
        .padding(if compact { 12.0 } else { 16.0 })
        .gap(10.0)
        .fill(p.bg_base)
        .child(skeleton_bar(p, if compact { 120.0 } else { 180.0 }, 12.0, 0.75))
        .child(skeleton_bar(p, if compact { 160.0 } else { 280.0 }, 10.0, 0.45))
        .child(skeleton_bar(p, if compact { 100.0 } else { 220.0 }, 10.0, 0.35));
    if !compact {
        body = body.child(skeleton_bar(p, 240.0, 10.0, 0.28));
    }
    body
}

/// Clean themed `oc-2` retry or stale-build reload prompt for a failed split Wasm surface.
#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
pub(crate) fn failed_pane(
    p: &Pal,
    key_prefix: &'static str,
    surface_name: &'static str,
    err: &LazyError<SplitError>,
    on_retry: fn(&mut App, &mut Tx),
) -> El {
    let stale = matches!(err, LazyError::Load(SplitError::Stale { .. }));
    let title = if stale {
        "A new version is available".to_owned()
    } else {
        format!("Couldn't load {surface_name}")
    };
    let detail = if stale {
        format!("Reload the page to open {surface_name} with the latest build.")
    } else if matches!(err, LazyError::TimedOut) {
        format!("Loading {surface_name} timed out. Check your connection and try again.")
    } else {
        "Check your connection and try again.".to_owned()
    };
    let k = &kit(p);
    let primary = if stale {
        let btn = widgets::button(t!("rune.plugins.reload"), ButtonVariant::Contrast)
            .on_press(move |s: &mut App, tx: &mut Tx| {
                tx.instant();
                if !reload_browser_page() {
                    on_retry(s, tx);
                }
            })
            .build(k);
        with_prefixed_key(key_prefix, "-reload", |key| btn.key(key))
    } else {
        let btn = widgets::button(t!("common.retry"), ButtonVariant::Contrast)
            .on_press(move |s: &mut App, tx: &mut Tx| {
                tx.instant();
                on_retry(s, tx);
            })
            .build(k);
        with_prefixed_key(key_prefix, "-retry", |key| btn.key(key))
    };
    with_prefixed_key(key_prefix, "-failed", |key| col().key(key))
        .w_full()
        .h_full()
        .grow(1.0)
        .shrink()
        .min_h(0.0)
        .center()
        .padding(16.0)
        .fill(p.bg_base)
        .child(
            col()
                .w_full()
                .max_w(360.0)
                .padding(18.0)
                .gap(10.0)
                .radius(10.0)
                .fill(p.layer1)
                .border(0.5, p.border_muted)
                .child(text(title).font(widgets::BODY_MED).color(p.text).wrap().w_full())
                .child(text(detail).font(widgets::BODY).color(p.muted).wrap().w_full())
                .child(row().gap(8.0).pt(4.0).child(primary)),
        )
}

#[cfg(target_arch = "wasm32")]
fn try_apply_web_update(window: &web_sys::Window) -> bool {
    use wasm_bindgen::{JsCast, JsValue};
    js_sys::Reflect::get(window, &JsValue::from_str("opencodeApplyWebUpdate"))
        .ok()
        .and_then(|v| v.dyn_into::<js_sys::Function>().ok())
        .and_then(|f| f.call0(window).ok())
        .and_then(|v| v.as_bool())
        == Some(true)
}

#[cfg(target_arch = "wasm32")]
fn call_location_reload(window: &web_sys::Window) -> bool {
    use wasm_bindgen::{JsCast, JsValue};
    let Ok(loc) = js_sys::Reflect::get(window, &JsValue::from_str("location")) else { return false };
    let Ok(reload) = js_sys::Reflect::get(&loc, &JsValue::from_str("reload")) else { return false };
    reload.dyn_into::<js_sys::Function>().is_ok_and(|func| func.call0(&loc).is_ok())
}

/// Applies a waiting web service-worker update when present, otherwise nudges
/// `registration.update()` (bounded by 1.5 s) before forcing `location.reload()`.
#[cfg(target_arch = "wasm32")]
pub(crate) fn reload_browser_page() -> bool {
    use wasm_bindgen::{JsCast, JsValue};
    let Some(window) = web_sys::window() else { return false };
    if try_apply_web_update(&window) {
        return true;
    }
    let reg_prom = js_sys::Reflect::get(&window, &JsValue::from_str("navigator"))
        .ok()
        .and_then(|nav| js_sys::Reflect::get(&nav, &JsValue::from_str("serviceWorker")).ok())
        .and_then(|sw| {
            let f = js_sys::Reflect::get(&sw, &JsValue::from_str("getRegistration"))
                .ok()?
                .dyn_into::<js_sys::Function>()
                .ok()?;
            f.call0(&sw).ok()?.dyn_into::<js_sys::Promise>().ok()
        });
    if let Some(reg_prom) = reg_prom {
        let win = window.clone();
        if spawn_async("split-reload", async move {
            let update_task = wasm_bindgen_futures::future_to_promise(async move {
                if let Ok(reg) = wasm_bindgen_futures::JsFuture::from(reg_prom).await
                    && let Ok(up) = js_sys::Reflect::get(&reg, &JsValue::from_str("update"))
                    && let Ok(up_fn) = up.dyn_into::<js_sys::Function>()
                    && let Ok(up_val) = up_fn.call0(&reg)
                    && let Ok(up_prom) = up_val.dyn_into::<js_sys::Promise>()
                {
                    let _ = wasm_bindgen_futures::JsFuture::from(up_prom).await;
                }
                Ok(JsValue::UNDEFINED)
            });
            let timer_win = win.clone();
            let timeout = js_sys::Promise::new(&mut |resolve, _| {
                if let Ok(st) = js_sys::Reflect::get(&timer_win, &JsValue::from_str("setTimeout"))
                    && let Ok(st_fn) = st.dyn_into::<js_sys::Function>()
                {
                    let _ = st_fn.call2(&timer_win, &resolve, &JsValue::from_f64(1500.0));
                } else {
                    let _ = resolve.call0(&JsValue::UNDEFINED);
                }
            });
            let pair = js_sys::Array::of2(&update_task, &timeout);
            let _ = wasm_bindgen_futures::JsFuture::from(js_sys::Promise::race(&pair)).await;
            if !try_apply_web_update(&win) {
                let _ = call_location_reload(&win);
            }
        })
        .is_ok()
        {
            return true;
        }
    }
    call_location_reload(&window)
}

#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn reload_browser_page() -> bool {
    false
}