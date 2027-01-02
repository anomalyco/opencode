//! The browser entry: the desktop app's window, as the page. The page's route opens its place
//! (`/server/<base64 server>/session/<id>`, `/settings`, `/automations`), its query names the server
//! (`?server=http://127.0.0.1:4096`) and the page-safe options [`page_args`] accepts (`?debug`,
//! `?zoom=1.25`, `?theme=dark`, and an older address's `?session=…` and `?settings`); unknown or
//! malformed query parameters and routes are ignored so a shared link never traps the module. The page (index.html) takes a password out of its address
//! before it loads this, and hands it to [`start`].

use std::cell::Cell;

use opencode_desktop::{App, web_api};
use wasm_bindgen::{JsCast, closure::Closure, prelude::wasm_bindgen};

use crate::{browser_history, icons};

#[wasm_bindgen(inline_js = "export function initialPointer() {\n  const hoverNone = matchMedia('(hover: none)').matches;\n  const coarse = matchMedia('(pointer: coarse)').matches;\n  const anyFine = matchMedia('(any-pointer: fine)').matches;\n  return (hoverNone ? 1 : 0) | (hoverNone && coarse && !anyFine ? 2 : 0) | (anyFine ? 4 : 0);\n}\nexport function watchAnyPointerFine(onChange) {\n  if (typeof matchMedia !== 'function') return;\n  const m = matchMedia('(any-pointer: fine)');\n  m.addEventListener('change', () => onChange(m.matches));\n}\nexport function initialCpuCanvasOnly() {\n  return !(globalThis.navigator && 'gpu' in globalThis.navigator) || globalThis.RUNE_CPU_FIRST === 'only';\n}\nexport function watchPermanentCpuCanvas(onChange) {\n  const permanentMarks = new Set(['web.gpu.failed', 'web.handover.failed']);\n  let settled = false;\n  let obs = null;\n  const finishPermanent = () => {\n    if (settled) return;\n    settled = true;\n    obs?.disconnect();\n    window.removeEventListener('runegpufallback', onFallback);\n    onChange(true);\n  };\n  const onFallback = () => finishPermanent();\n  window.addEventListener('runegpufallback', onFallback);\n  if (typeof PerformanceObserver !== 'undefined') {\n    obs = new PerformanceObserver(list => {\n      for (const entry of list.getEntries()) {\n        if (settled) return;\n        if (permanentMarks.has(entry.name)) {\n          finishPermanent();\n          return;\n        }\n        if (entry.name === 'web.gpu.lost') {\n          onChange(true);\n        } else if (entry.name === 'web.gpu.restored') {\n          onChange(false);\n        }\n      }\n    });\n    try { obs.observe({ type: 'mark', buffered: true }); } catch {}\n  }\n}\nexport function watchKeyboardDismiss(onDismiss) {\n  let touchDown = 0;\n  window.addEventListener('touchstart', () => { touchDown++; }, { passive: true, capture: true });\n  const end = () => { touchDown = Math.max(0, touchDown - 1); };\n  window.addEventListener('touchend', end, { passive: true, capture: true });\n  window.addEventListener('touchcancel', end, { passive: true, capture: true });\n  window.addEventListener('focusout', ev => {\n    const tag = ev.target?.tagName;\n    if (tag !== 'TEXTAREA' && tag !== 'INPUT') return;\n    queueMicrotask(() => {\n      if (touchDown > 0) return;\n      const a = document.activeElement?.tagName;\n      if (a === 'TEXTAREA' || a === 'INPUT') return;\n      onDismiss();\n    });\n  });\n}\nexport function watchDevicePixelRatio(onChange) {\n  const read = () => {\n    const dpr = window.devicePixelRatio;\n    return typeof dpr === 'number' && Number.isFinite(dpr) && dpr > 0 ? dpr : 0;\n  };\n  let last = read();\n  let media = null;\n  let rafId = 0;\n  const watch = () => {\n    media?.removeEventListener('change', onMediaChange);\n    media = null;\n    if (last <= 0 || typeof matchMedia !== 'function') return;\n    let m = matchMedia(`(resolution: ${last}dppx)`);\n    if (!m.matches) {\n      const wk = matchMedia(`(-webkit-device-pixel-ratio: ${last})`);\n      if (wk.matches) m = wk;\n    }\n    media = m;\n    media.addEventListener('change', onMediaChange, { once: true });\n  };\n  const check = (rewatchIfUnchanged) => {\n    const next = read();\n    if (next === last) {\n      if (rewatchIfUnchanged) watch();\n      return;\n    }\n    last = next;\n    watch();\n    if (next > 0) onChange(next);\n  };\n  const onMediaChange = () => check(true);\n  const onResize = () => {\n    if (rafId) return;\n    rafId = requestAnimationFrame(() => {\n      rafId = 0;\n      check(false);\n    });\n  };\n  watch();\n  window.addEventListener('resize', onResize, { passive: true });\n}\n")]
extern "C" {
    #[wasm_bindgen(js_name = initialPointer)]
    fn initial_pointer() -> u32;
    #[wasm_bindgen(js_name = watchAnyPointerFine)]
    fn watch_any_pointer_fine(on_change: &js_sys::Function);
    #[wasm_bindgen(js_name = initialCpuCanvasOnly)]
    fn initial_cpu_canvas_only() -> bool;
    #[wasm_bindgen(js_name = watchPermanentCpuCanvas)]
    fn watch_permanent_cpu_canvas(on_change: &js_sys::Function);
    #[wasm_bindgen(js_name = watchKeyboardDismiss)]
    fn watch_keyboard_dismiss(on_dismiss: &js_sys::Function);
    #[wasm_bindgen(js_name = watchDevicePixelRatio)]
    fn watch_device_pixel_ratio(on_change: &js_sys::Function);
}

thread_local! {
    /// Cached `window.devicePixelRatio`, initialized once at boot and updated by DPR
    /// media-query / rAF-coalesced resize checks so `poll` never crosses JS FFI on every frame.
    static CACHED_DPR: Cell<Option<f32>> = const { Cell::new(None) };
}

#[cfg(feature = "playground")]
mod preview {
    use std::cell::Cell;

    use opencode_desktop::web_api;

    /// Validated initial preview target for the opt-in static browser playground.
    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub(crate) enum Target {
        /// Default built-in live streaming session fixture (`/`, `?scene=streaming`, or any
        /// unknown selector so shared/stale links stay safely in preview).
        StreamingSession,
        /// Interactive storybook opened once on `Composer/Composer` (`?story=Composer/Composer`).
        ComposerStory,
    }

    /// Explicit one-shot launch state machine for opening the requested interactive story once
    /// after the fixture world mounts.
    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub(crate) enum LaunchState {
        PendingStory,
        Active,
    }

    pub(crate) enum LaunchEvent {
        Ready,
    }

    pub(crate) enum LaunchEffect {
        None,
        OpenPlayground,
    }

    pub(crate) fn step(state: &mut LaunchState, event: LaunchEvent) -> LaunchEffect {
        match (*state, event) {
            (LaunchState::PendingStory, LaunchEvent::Ready) => {
                *state = LaunchState::Active;
                LaunchEffect::OpenPlayground
            }
            (LaunchState::Active, LaunchEvent::Ready) => LaunchEffect::None,
        }
    }

    thread_local! {
        static STATE: Cell<LaunchState> = const { Cell::new(LaunchState::Active) };
    }

    pub(crate) fn parse_target() -> Target {
        let Some(search) = web_sys::window().and_then(|w| w.location().search().ok()) else {
            return Target::StreamingSession;
        };
        let Ok(params) = web_sys::UrlSearchParams::new_with_str(&search) else {
            return Target::StreamingSession;
        };
        match params.get("story") {
            Some(story) if story == web_api::PREVIEW_STORY => Target::ComposerStory,
            _ => Target::StreamingSession,
        }
    }

    pub(crate) fn init(target: Target) {
        STATE.set(match target {
            Target::ComposerStory => LaunchState::PendingStory,
            Target::StreamingSession => LaunchState::Active,
        });
    }

    pub(crate) fn on_ready(tx: &mut rune::Tx) -> bool {
        let mut state = STATE.get();
        let effect = step(&mut state, LaunchEvent::Ready);
        STATE.set(state);
        match effect {
            LaunchEffect::OpenPlayground => {
                tx.open_playground();
                true
            }
            LaunchEffect::None => false,
        }
    }
}

/// Build-mode marker inspected by `scripts/web-page.mjs` so `-SkipCargo` and `-NoBuild`
/// cannot pair a default production wasm with a playground HTML shell or vice versa.
#[cfg(feature = "playground")]
#[wasm_bindgen]
pub fn playground_mode() -> bool {
    true
}

/// The page calls this once the module is in, with the resolved page server base URL (same-origin
/// mount base or explicit `?server=`) and optional token/password. Background work runs as browser
/// microtask futures via `opencode_kit::async_task` without blocking the page.
#[wasm_bindgen]
pub fn start(server: Option<String>, password: Option<String>) {
    let pointer = initial_pointer();
    opencode_ui::style::set_any_pointer_fine(pointer & 4 != 0);
    opencode_ui::style::set_pointer(pointer & 1 != 0, pointer & 2 != 0);
    let cpu_only = initial_cpu_canvas_only();
    opencode_ui::style::set_permanent_cpu_canvas(cpu_only);
    // The dictionaries beside the page (`spell/`, scripts/web.ps1).
    rune::spell::set_web_dictionaries(&["en-US"]);
    CACHED_DPR.set(device_scale());
    // The page's arguments first: the storage and the app's spec read them.
    #[cfg_attr(feature = "playground", allow(unused_mut))]
    let (mut args, opens) = page_args();
    #[cfg(not(feature = "playground"))]
    let resolved_server = server.as_deref().map(str::trim).filter(|s| !s.is_empty()).map(str::to_owned);
    #[cfg(not(feature = "playground"))]
    if let Some(srv) = &resolved_server {
        args.push("--server".into());
        args.push(srv.clone());
    }
    rune::tooling::set_extra_args(args.clone());
    #[cfg(feature = "playground")]
    {
        let _ = (server, password);
        preview::init(preview::parse_target());
        web_api::init_features();
        let cpu_only = cpu_only || web_api::launch_cpu_only();
        if cpu_only {
            opencode_ui::style::set_permanent_cpu_canvas(true);
        }
        // Zero-backend preview: leave storage strictly in-memory (no localStorage/IndexedDB open,
        // no live discovery, no first reads, no pagehide flush).
        let app_spec = rune::AppSpec {
            families: web_api::launch_families(),
            poll: Some(poll),
            ..web_api::spec(web_api::new_preview_app)
        };
        let app = attach_fonts(web_api::rune_app(app_spec).args(args));
        let handle = app.handle();
        let wake = web_api::launch_inbox_waker(handle.clone());
        let i18n_wake = wake.clone();
        opencode_i18n::on_loaded(move || i18n_wake());
        let syntax_handle = handle.clone();
        rune_kit::syntax::set_web_waker(move || {
            syntax_handle.update(|_, tx| tx.wake_after(std::time::Duration::ZERO));
        });
        let mermaid_handle = handle.clone();
        rune_kit::mermaid::set_web_waker(move || {
            mermaid_handle.update(|_, tx| tx.wake_after(std::time::Duration::ZERO));
        });
        browser_history::listen(handle.clone());
        sync_device_scale(handle.clone());
        sync_keyboard_dismiss(handle.clone());
        sync_any_pointer_fine(handle.clone());
        if !cpu_only {
            sync_permanent_cpu_canvas(handle.clone());
        }
        web_api::attach_perf(app, move || {
            let mut s = web_api::new_preview_app();
            if opens == Opens::Settings && !web_api::settings_open(&s) {
                s.open_settings();
            }
            if let Some(dpr) = CACHED_DPR.get() {
                let _ = web_api::set_window_scale(&mut s, dpr);
                opencode_ui::scroller::set_device_scale(web_api::view_scale(&s));
            }
            if let Some(width) = viewport_width() {
                web_api::seed_narrow(&mut s, width);
            }
            web_api::set_inbox_wake(&mut s, wake);
            s
        })
        .on_ready(move |_| {
            handle.update_if(|s, tx| {
                let ready = web_api::launch_ready(s, tx);
                let opened = preview::on_ready(tx);
                ready || opened
            });
            icons::start_lazy_load(handle.clone());
        })
        .on_rest(web_api::rest)
        .on_active_trim(web_api::active_trim)
        .run();
    }
    #[cfg(not(feature = "playground"))]
    {
        if let (Some(srv), Some(password)) = (&resolved_server, password.filter(|p| !p.is_empty())) {
            opencode_kit::local_service::remember_page_password(srv, &password);
        }
        // The app's state: the browser's storage, as the database is natively.
        web_api::init_features();
        web_api::storage_start();
        let cpu_only = cpu_only || web_api::launch_cpu_only();
        if cpu_only {
            opencode_ui::style::set_permanent_cpu_canvas(true);
        }
        // Start the reads before the first view. If they are already in, setup can connect here.
        web_api::launch_defer();
        web_api::launch_start_first_reads();
        let app_spec = rune::AppSpec { families: web_api::launch_families(), poll: Some(poll), ..web_api::spec(web_api::new_app) };
        let app = attach_fonts(web_api::rune_app(app_spec).args(args));
        let handle = app.handle();
        let wake = web_api::launch_inbox_waker(handle.clone());
        let i18n_wake = wake.clone();
        opencode_i18n::on_loaded(move || i18n_wake());
        let storage_wake = wake.clone();
        opencode_storage::on_write_trouble(move || storage_wake());
        let syntax_handle = handle.clone();
        rune_kit::syntax::set_web_waker(move || {
            syntax_handle.update(|_, tx| tx.wake_after(std::time::Duration::ZERO));
        });
        let mermaid_handle = handle.clone();
        rune_kit::mermaid::set_web_waker(move || {
            mermaid_handle.update(|_, tx| tx.wake_after(std::time::Duration::ZERO));
        });
        browser_history::listen(handle.clone());
        sync_device_scale(handle.clone());
        sync_keyboard_dismiss(handle.clone());
        sync_any_pointer_fine(handle.clone());
        if !cpu_only {
            sync_permanent_cpu_canvas(handle.clone());
        }
        flush_on_pagehide();
        web_api::attach_perf(app, move || {
            let mut s = web_api::new_app();
            if opens == Opens::Settings && !web_api::settings_open(&s) {
                s.open_settings();
            }
            if let Some(dpr) = CACHED_DPR.get() {
                let _ = web_api::set_window_scale(&mut s, dpr);
                opencode_ui::scroller::set_device_scale(web_api::view_scale(&s));
            }
            if let Some(width) = viewport_width() {
                web_api::seed_narrow(&mut s, width);
            }
            web_api::set_inbox_wake(&mut s, wake);
            s
        })
        .on_ready(move |_| {
            web_api::storage_presented();
            handle.update_if(move |s, tx| {
                let ready = web_api::launch_ready(s, tx);
                // The launch restores the last tab: the address's place goes over it.
                match opens {
                    Opens::Settings if !web_api::settings_open(s) => s.open_settings(),
                    Opens::Automations => web_api::open_automations(s, tx),
                    _ => return ready,
                }
                true
            });
            icons::start_lazy_load(handle.clone());
        })
        .on_rest(web_api::rest)
        .on_active_trim(web_api::active_trim)
        .on_quit(|s, _| {
            // Reversible, idempotent flush inside Rune's synchronous pagehide hook: lands
            // debounced tabs, routes, drafts, and terminals without destructive server teardown
            // or undo commits so BFCache hide/restore resumes cleanly.
            s.poll_restore(true);
            web_api::terminal_flush();
            web_api::storage_flush(opencode_storage::FlushReason::Close, false);
        })
        .run();
    }
}

/// Attaches pre-Frame-0 WOFF2 fonts (`EAGER_FONT_URLS`) and post-Frame-1 deferred fonts
/// (`LATE_FONTS`, excluding optional on-demand `CommitMono` cuts).
fn attach_fonts(app: rune::App<App>) -> rune::App<App> {
    let app = web_api::EAGER_FONT_URLS
        .iter()
        .copied()
        .fold(app, |app, url| app.font_url(url));
    web_api::LATE_FONTS
        .iter()
        .copied()
        .filter(|&url| !web_api::is_commit_mono_font(url))
        .fold(app, |app, url| app.font_url_later(url))
}

/// The page's device pixel ratio, when the browser gives a usable one.
fn device_scale() -> Option<f32> {
    web_sys::window()
        .map(|w| w.device_pixel_ratio() as f32)
        .filter(|&v| v.is_finite() && v > 0.0)
}

/// The page's initial CSS viewport width (`window.innerWidth`), when the browser gives a usable one.
fn viewport_width() -> Option<f32> {
    web_sys::window()
        .and_then(|w| w.inner_width().ok())
        .and_then(|v| v.as_f64())
        .map(|v| v as f32)
        .filter(|&v| v.is_finite() && v > 0.0)
}

/// Keeps `CACHED_DPR` and `App::window.scale` synced on DPR media-query changes and rAF-coalesced
/// `window.resize` DPR checks (catching fractional zoom without `visualViewport` keyboard/scroll
/// spam or crossing JS FFI on every `poll`).
fn sync_device_scale(handle: rune::AppHandle<App>) {
    let on_change = Closure::<dyn FnMut(f64)>::new(move |dpr: f64| {
        let dpr = dpr as f32;
        if !dpr.is_finite() || dpr <= 0.0 {
            return;
        }
        CACHED_DPR.set(Some(dpr));
        handle.update_if(move |s, _| {
            if web_api::set_window_scale(s, dpr) {
                opencode_ui::scroller::set_device_scale(web_api::view_scale(s));
                true
            } else {
                false
            }
        });
    });
    watch_device_pixel_ratio(on_change.as_ref().unchecked_ref());
    on_change.forget();
}

/// The app's poll, then the browser's history catching up with where it went.
fn poll(s: &mut App, now: f64, tx: &mut rune::Tx) -> bool {
    if let Some(dpr) = CACHED_DPR.get() {
        let _ = web_api::set_window_scale(s, dpr);
    }
    let changed = web_api::poll(s, now, tx);
    browser_history::sync(s);
    changed
}

/// On a phone or tablet, dismissing the OS soft keyboard blurs the hidden `<textarea>` without
/// touching the canvas: mirror that blur back into `App` so the next tap on a `preserve_focus`
/// button doesn't raise the keyboard again.
fn sync_keyboard_dismiss(handle: rune::AppHandle<App>) {
    let on_dismiss = Closure::<dyn FnMut()>::new(move || {
        handle.update_if(|s, _| {
            if !opencode_ui::style::touch_controls() {
                return false;
            }
            web_api::dismiss_touch_keyboard(s)
        });
    });
    watch_keyboard_dismiss(on_dismiss.as_ref().unchecked_ref());
    on_dismiss.forget();
}

/// Tracks `(any-pointer: fine)` so hybrid touch laptops/2-in-1s with a mouse or trackpad are not
/// treated as touch-only devices (keeping plain Enter as prompt submit).
fn sync_any_pointer_fine(handle: rune::AppHandle<App>) {
    let on_change = Closure::<dyn FnMut(bool)>::new(move |fine: bool| {
        handle.update_if(move |_, _| {
            if opencode_ui::style::any_pointer_fine() == fine {
                return false;
            }
            opencode_ui::style::set_any_pointer_fine(fine);
            true
        });
    });
    watch_any_pointer_fine(on_change.as_ref().unchecked_ref());
    on_change.forget();
}

/// Tracks WebGPU fallback and transient device-loss recovery: `web.gpu.lost` temporarily switches
/// `backdrop_blur` surfaces to flat tint, `web.gpu.restored` re-enables GPU blur, and permanent
/// failures (`web.gpu.failed`, `web.handover.failed`, `runegpufallback`) lock flat tint on.
fn sync_permanent_cpu_canvas(handle: rune::AppHandle<App>) {
    let on_change = Closure::<dyn FnMut(bool)>::new(move |permanent: bool| {
        handle.update_if(move |_, _| {
            if opencode_ui::style::permanent_cpu_canvas() == permanent {
                return false;
            }
            opencode_ui::style::set_permanent_cpu_canvas(permanent);
            true
        });
    });
    watch_permanent_cpu_canvas(on_change.as_ref().unchecked_ref());
    on_change.forget();
}

/// Flushes queued terminal snapshots and write-behind storage buffers synchronously on
/// `pagehide` (covering early startup before `App::on_quit` mounts) and `visibilitychange` hides
/// without queueing duplicate callbacks that would re-run after BFCache restore.
#[cfg(not(feature = "playground"))]
fn flush_on_pagehide() {
    let Some(window) = web_sys::window() else { return };
    let on_hide = Closure::<dyn FnMut()>::new(|| {
        web_api::terminal_flush();
        web_api::storage_flush(opencode_storage::FlushReason::Close, false);
    });
    window.add_event_listener_with_callback("pagehide", on_hide.as_ref().unchecked_ref()).ok();
    on_hide.forget();
    let on_show = Closure::<dyn FnMut()>::new(|| {
        if opencode_storage::write_trouble().is_some() {
            web_api::storage_flush(opencode_storage::FlushReason::Hide, false);
        }
    });
    window.add_event_listener_with_callback("pageshow", on_show.as_ref().unchecked_ref()).ok();
    on_show.forget();
    if let Some(doc) = window.document() {
        let on_vis = Closure::<dyn FnMut()>::new(|| {
            if web_sys::window().and_then(|w| w.document()).is_some_and(|d| d.hidden()) {
                web_api::terminal_flush();
                web_api::storage_flush(opencode_storage::FlushReason::Hide, false);
            } else if opencode_storage::write_trouble().is_some() {
                web_api::storage_flush(opencode_storage::FlushReason::Hide, false);
            }
        });
        doc.add_event_listener_with_callback("visibilitychange", on_vis.as_ref().unchecked_ref()).ok();
        on_vis.forget();
    }
}

/// Known, validated page query parameters mapped to app arguments. CLI-only, headless and
/// filesystem flags (`?help`, `?scale=…`, `?scene=…`, `?fixture=…`, `?snap=…`), malformed values
/// and arbitrary link parameters (`?utm_source=…`) are ignored rather than trapping before the
/// first frame.
fn page_args() -> (Vec<String>, Opens) {
    let Some(location) = web_sys::window().map(|w| w.location()) else {
        return (Vec::new(), Opens::Nothing);
    };
    let Ok(params) = web_sys::UrlSearchParams::new_with_str(&location.search().unwrap_or_default()) else {
        return (Vec::new(), Opens::Nothing);
    };
    let mut out = Vec::new();
    let mut opens = Opens::Nothing;
    for entry in params.entries().into_iter().flatten() {
        let pair = js_sys::Array::from(&entry);
        let (Some(key), value) = (pair.get(0).as_string(), pair.get(1).as_string().unwrap_or_default()) else { continue };
        match key.as_str() {
            // `?server=` is validated exclusively by `boot.js` and passed via `start(server, password)`.
            "server" => {}
            "session" | "directory" if cfg!(feature = "playground") => {}
            "session" | "directory" | "language" | "tab-layout" | "preset" | "ui-font" | "code-font" | "font-smoothing" => {
                if !value.is_empty() {
                    out.push(["--", key.as_str()].concat());
                    out.push(value);
                }
            }
            "theme" if matches!(value.as_str(), "light" | "dark") => {
                out.push("--theme".into());
                out.push(value);
            }
            "scroll-bars" if matches!(value.as_str(), "when-scrolling" | "always" | "automatic") => {
                out.push("--scroll-bars".into());
                out.push(value);
            }
            "zoom" if value.parse::<f32>().is_ok_and(f32::is_finite) => {
                out.push("--zoom".into());
                out.push(value);
            }
            "egg-seed" if value.parse::<u32>().is_ok() => {
                out.push("--egg-seed".into());
                out.push(value);
            }
            "settings" if !matches!(value.as_str(), "0" | "false") => opens = Opens::Settings,
            "debug" | "reduced-motion" | "sidebar-closed" | "read-only" | "no-plugins" | "plugins-eager" | "no-stream" => {
                if !matches!(value.as_str(), "0" | "false") {
                    out.push(["--", key.as_str()].concat());
                }
            }
            _ => {}
        }
    }
    // The route under the page's mount, the address the app gives each place (`browser_history`).
    let path = location.pathname().unwrap_or_default();
    let route = path.strip_prefix(browser_history::mount().as_str()).unwrap_or_default().trim_end_matches('/');
    let mut segments = route.split('/');
    match (segments.next(), segments.next(), segments.next(), segments.next(), segments.next()) {
        (Some("settings"), ..) => opens = Opens::Settings,
        (Some("automations"), None, ..) => opens = Opens::Automations,
        (Some("server"), Some(server), Some("session"), Some(id), None)
            if cfg!(not(feature = "playground")) && !server.is_empty() && !id.is_empty() && !out.iter().any(|a| a == "--session") =>
        {
            out.push("--session".into());
            out.push(id.to_owned());
        }
        _ => {}
    }
    (out, opens)
}

/// The place the page's address opens over the app's own launch route.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Opens {
    Nothing,
    Settings,
    Automations,
}
