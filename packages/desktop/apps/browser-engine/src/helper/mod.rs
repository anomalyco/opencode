//! CEF subprocess handler (`HelperCefApp` + `HelperRenderProcessHandler`), shared by:
//! - Windows: `RunWinMain` in `opencode-browser-engine.dll` (launched via CEF's sandboxed `bootstrap.exe`).
//! - macOS / Linux: `opencode-browser-engine-helper` binary (macOS initializes `libcef_sandbox.dylib`
//!   before loading `Chromium Embedded Framework.framework`).
//!
//! Runs inside sandboxed renderer, GPU, and utility subprocesses: never touches the filesystem,
//! registry, sockets, or pipes directly.

#[cfg(not(windows))]
use std::cell::RefCell;

use cef::rc::Rc as _;
use cef::{
    App, Browser, CefString, DictionaryValue, Frame, ImplApp, ImplBrowser, ImplDictionaryValue,
    ImplFrame, ImplListValue, ImplProcessMessage, ImplRenderProcessHandler, ImplV8Context,
    ImplV8Value, LoadHandler, ProcessId, ProcessMessage, RenderProcessHandler, SchemeRegistrar,
    V8Context, WrapApp, WrapRenderProcessHandler, sys, wrap_app, wrap_render_process_handler,
};
#[cfg(not(windows))]
use cef::{
    ImplLoadHandler, ImplTask, ImplTaskRunner, Task, ThreadId, TransitionType, WrapLoadHandler,
    WrapTask, wrap_load_handler, wrap_task,
};

mod notifications;
mod playback;
#[cfg(not(windows))]
mod passkeys;

use crate::preview::scheme as preview_scheme;

/// DENY-BY-DEFAULT V8 lockdown for ANY non-main extension subframe (any depth, including
/// `chrome-extension://`, `about:blank`, `about:srcdoc`, `blob:`, `data:`).
/// Walks `chrome` / `browser`'s own property keys and locks every key NOT in
/// `{runtime, i18n, storage, dom}` (plus `alwaysLock` lazy API names and
/// `runtime.{connectNative,sendNativeMessage}`) to non-configurable `undefined` BEFORE line 1 of
/// any script runs.
const CHILD_FRAME_V8_LOCKDOWN_JS: &str = r#"(function(){
  var allowed = { runtime: 1, i18n: 1, storage: 1, dom: 1 };
  var alwaysLock = [
    "tabs","windows","action","browserAction","pageAction","contextMenus","webNavigation",
    "downloads","management","notifications","permissions","history","bookmarks","sessions",
    "privacy","fontSettings","identity","sidePanel","search","contentSettings",
    "desktopCapture","tabCapture","pageCapture","webAuthenticationProxy","browsingData",
    "system","userScripts","tts","ttsEngine","debugger","proxy","topSites","readingList",
    "tabGroups","omnibox","devtools","extension","commands","webRequest",
    "declarativeNetRequest","scripting","offscreen","cookies","alarms","idle","power",
    "app","csi","loadTimes","gcm","instanceID","declarativeContent"
  ];
  var lockProp = function(obj, key) {
    try {
      Object.defineProperty(obj, key, {
        value: undefined,
        configurable: false,
        enumerable: false,
        writable: false
      });
    } catch (e) {}
  };
  var roots = ["chrome","browser"];
  for (var r = 0; r < roots.length; r++) {
    var root;
    try { root = globalThis[roots[r]]; } catch (e) { continue; }
    if (!root || typeof root !== "object") continue;
    var keys = [];
    try { keys = Object.getOwnPropertyNames(root); } catch (e) {}
    for (var k = 0; k < keys.length; k++) {
      var name = keys[k];
      if (!Object.prototype.hasOwnProperty.call(allowed, name)) {
        lockProp(root, name);
      }
    }
    for (var i = 0; i < alwaysLock.length; i++) {
      lockProp(root, alwaysLock[i]);
    }
    try {
      var rt = root.runtime;
      if (rt && typeof rt === "object") {
        lockProp(rt, "connectNative");
        lockProp(rt, "sendNativeMessage");
      }
    } catch (e) {}
  }
})();"#;

fn is_extension_url(url: &str) -> bool {
    (url.len() >= 19 && url.as_bytes()[..19].eq_ignore_ascii_case(b"chrome-extension://"))
        || (url.len() >= 24 && url.as_bytes()[..24].eq_ignore_ascii_case(b"blob:chrome-extension://"))
}

pub(crate) fn is_preview_url(url: &str) -> bool {
    url.len() >= 13 && url.as_bytes()[..13].eq_ignore_ascii_case(b"oc-preview://")
}

pub(crate) fn is_extension_tree(browser: Option<&Browser>, frame: &Frame) -> bool {
    let mut cur = Some(frame.clone());
    for _ in 0..64 {
        let Some(f) = cur else { break };
        if is_extension_url(&CefString::from(&f.url()).to_string()) {
            return true;
        }
        cur = f.parent();
    }
    browser
        .and_then(|b| b.main_frame())
        .is_some_and(|mf| is_extension_url(&CefString::from(&mf.url()).to_string()))
}

pub(crate) fn is_main_world(frame: &Frame, ctx: &V8Context) -> bool {
    let Some(main_ctx) = frame.v8_context() else { return true };
    let mut copy = ctx.clone();
    main_ctx.is_same(Some(&mut copy)) != 0
}

pub(crate) fn is_same_context(a: &V8Context, b: &V8Context) -> bool {
    if a.is_valid() == 0 || b.is_valid() == 0 {
        return false;
    }
    let mut copy = b.clone();
    a.is_same(Some(&mut copy)) != 0
}

/// Neutralizes every non-allow-listed `chrome.*` / `browser.*` API in ANY non-main extension
/// subframe directly inside V8's `on_context_created` BEFORE line 1 of any script (or synchronous
/// `document.write` / Custom Element `connectedCallback` / `Range.insertNode` / `setHTMLUnsafe`)
/// can observe `window[0]`.
fn lockdown_extension_child_frame(
    browser: Option<&Browser>,
    frame: Option<&Frame>,
    context: Option<&V8Context>,
) {
    let (Some(frame), Some(ctx)) = (frame, context) else { return };
    if frame.is_main() != 0 {
        return;
    }
    if ctx.enter() == 0 {
        return;
    }
    let has_ext_root = is_extension_tree(browser, frame)
        || ctx
            .global()
            .and_then(|g| g.value_bykey(Some(&CefString::from("chrome"))))
            .filter(|c| c.is_object() != 0)
            .and_then(|c| c.value_bykey(Some(&CefString::from("runtime"))))
            .filter(|r| r.is_object() != 0)
            .and_then(|r| r.value_bykey(Some(&CefString::from("id"))))
            .is_some_and(|id| id.is_string() != 0);
    if has_ext_root {
        let mut retval = None;
        let mut exception = None;
        let _ = ctx.eval(
            Some(&CefString::from(CHILD_FRAME_V8_LOCKDOWN_JS)),
            Some(&CefString::from("opencode-child-lockdown.js")),
            1,
            Some(&mut retval),
            Some(&mut exception),
        );
    }
    let _ = ctx.exit();
}

/// Explicit queue state for main-world contexts awaiting post-`InstallConditionalFeatures()`
/// injection of `[SecureContext]` renderer bridges (`host_clipboard` and `passkeys`).
#[cfg(not(windows))]
enum DeferredContexts {
    Idle,
    Scheduled(Vec<V8Context>),
}

#[cfg(not(windows))]
impl DeferredContexts {
    /// Enqueues `ctx` and returns `true` on `Idle -> Scheduled` so a single flush task covers
    /// every context created before the task runs.
    fn enqueue(&mut self, ctx: V8Context) -> bool {
        match self {
            Self::Idle => {
                *self = Self::Scheduled(vec![ctx]);
                true
            }
            Self::Scheduled(list) => {
                list.retain(|c| c.is_valid() != 0);
                if !list.iter().any(|c| is_same_context(c, &ctx)) {
                    list.push(ctx);
                }
                false
            }
        }
    }

    fn retain_valid(&mut self, mut keep: impl FnMut(&V8Context) -> bool) {
        if let Self::Scheduled(list) = self {
            list.retain(|c| c.is_valid() != 0 && keep(c));
            if list.is_empty() {
                *self = Self::Idle;
            }
        }
    }

    fn pop(&mut self) -> Option<V8Context> {
        let Self::Scheduled(list) = self else {
            return None;
        };
        let next = if list.is_empty() { None } else { Some(list.remove(0)) };
        if list.is_empty() {
            *self = Self::Idle;
        }
        next
    }

    fn take(&mut self) -> Vec<V8Context> {
        match std::mem::replace(self, Self::Idle) {
            Self::Idle => Vec::new(),
            Self::Scheduled(list) => list,
        }
    }
}

#[cfg(not(windows))]
thread_local! {
    static DEFERRED_CONTEXTS: RefCell<DeferredContexts> = const { RefCell::new(DeferredContexts::Idle) };
}

#[cfg(not(windows))]
fn install_post_conditional(browser: &Browser, frame: &Frame, ctx: &V8Context) {
    if ctx.is_valid() == 0
        || frame.is_valid() == 0
        || !is_main_world(frame, ctx)
        || is_extension_tree(Some(browser), frame)
        || is_preview_url(&CefString::from(&frame.url()).to_string())
    {
        return;
    }
    if crate::host_clipboard::is_enabled(browser.identifier()) {
        crate::host_clipboard::install(browser, frame, ctx);
    }
    passkeys::install(browser, frame, ctx);
}

#[cfg(not(windows))]
fn remove_deferred(ctx: &V8Context) {
    DEFERRED_CONTEXTS.with(|cell| {
        cell.borrow_mut().retain_valid(|c| !is_same_context(c, ctx));
    });
}

#[cfg(not(windows))]
fn prune_deferred_browser(browser_id: i32) {
    DEFERRED_CONTEXTS.with(|cell| {
        cell.borrow_mut()
            .retain_valid(|c| c.browser().is_some_and(|b| b.identifier() != browser_id));
    });
}

#[cfg(not(windows))]
fn enqueue_post_conditional(
    browser: Option<&Browser>,
    frame: Option<&Frame>,
    context: Option<&V8Context>,
) {
    let (Some(browser), Some(frame), Some(ctx)) = (browser, frame, context) else { return };
    if ctx.is_valid() == 0
        || !is_main_world(frame, ctx)
        || is_extension_tree(Some(browser), frame)
        || is_preview_url(&CefString::from(&frame.url()).to_string())
    {
        return;
    }
    let should_post = DEFERRED_CONTEXTS.with(|cell| cell.borrow_mut().enqueue(ctx.clone()));
    if should_post {
        let mut task = PostConditionalInstallTask::new();
        let posted = ctx
            .task_runner()
            .is_some_and(|runner| runner.post_task(Some(&mut task)) != 0);
        if !posted && cef::post_task(ThreadId::RENDERER, Some(&mut task)) == 0 {
            DEFERRED_CONTEXTS.with(|cell| {
                let _ = cell.borrow_mut().take();
            });
        }
    }
}

#[cfg(not(windows))]
wrap_task! {
    struct PostConditionalInstallTask;

    impl Task {
        fn execute(&self) {
            loop {
                let next = DEFERRED_CONTEXTS.with(|cell| cell.borrow_mut().pop());
                let Some(ctx) = next else { break };
                if ctx.is_valid() == 0 {
                    continue;
                }
                let (Some(browser), Some(frame)) = (ctx.browser(), ctx.frame()) else {
                    continue;
                };
                install_post_conditional(&browser, &frame, &ctx);
            }
        }
    }
}

#[cfg(not(windows))]
wrap_load_handler! {
    struct HelperLoadHandler;

    impl LoadHandler {
        fn on_load_start(
            &self,
            browser: Option<&mut Browser>,
            frame: Option<&mut Frame>,
            _transition_type: TransitionType,
        ) {
            if cfg!(windows) {
                return;
            }
            let (Some(browser), Some(frame)) = (browser.as_deref(), frame.as_deref()) else {
                return;
            };
            if frame.is_valid() == 0
                || is_extension_tree(Some(browser), frame)
                || is_preview_url(&CefString::from(&frame.url()).to_string())
            {
                return;
            }
            // Hold no `HOST_CLIPBOARD_BROWSERS` lock or `RefCell` borrow across
            // `frame.v8_context()`: lazy `LocalWindowProxy` init can re-enter `on_context_created`.
            let Some(ctx) = frame.v8_context() else { return };
            remove_deferred(&ctx);
            install_post_conditional(browser, frame, &ctx);
        }
    }
}

/// Browsers the engine created print-gated (agent-driven or preview at birth: `extra_info`'s
/// `opencode.print_gated`). Every frame's context in them gets `PRINT_LOCK_JS` before any page
/// script, so `window.print()` can never open the native dialog that stops the whole engine (#662).
static PRINT_GATED: std::sync::Mutex<Vec<i32>> = std::sync::Mutex::new(Vec::new());

const PRINT_LOCK_JS: &str = r#"(function(){
  var p = globalThis.print;
  if (typeof p !== "function") return;
  Object.defineProperty(globalThis, "print", {
    __proto__: null,
    value: new Proxy(p, { __proto__: null, apply: function() { return undefined; } }),
    writable: false, configurable: false, enumerable: true
  });
})();"#;

fn lock_print(browser: Option<&Browser>, context: Option<&V8Context>) {
    let (Some(browser), Some(ctx)) = (browser, context) else { return };
    let gated = PRINT_GATED.lock().unwrap().contains(&browser.identifier());
    if !gated || ctx.enter() == 0 {
        return;
    }
    let (mut retval, mut exception) = (None, None);
    let _ = ctx.eval(Some(&CefString::from(PRINT_LOCK_JS)), Some(&CefString::from("opencode-print-lock.js")), 1, Some(&mut retval), Some(&mut exception));
    let _ = ctx.exit();
}

fn send_renderer_pid(frame: Option<Frame>) {
    let Some(frame) = frame else { return };
    if frame.is_main() == 0 {
        return;
    }
    let Some(mut msg) = cef::process_message_create(Some(&"opencode.renderer_pid".into())) else {
        return;
    };
    if let Some(args) = msg.argument_list() {
        args.set_int(0, std::process::id() as i32);
        frame.send_process_message(sys::cef_process_id_t::PID_BROWSER.into(), Some(&mut msg));
    }
}

wrap_render_process_handler! {
    struct HelperRenderProcessHandler;

    impl RenderProcessHandler {
        fn on_browser_created(&self, browser: Option<&mut Browser>, extra_info: Option<&mut DictionaryValue>) {
            let gated = extra_info.as_deref().is_some_and(|d| d.bool(Some(&CefString::from("opencode.print_gated"))) != 0);
            if let Some(b) = browser.as_deref().filter(|_| gated) {
                PRINT_GATED.lock().unwrap().push(b.identifier());
            }
            crate::host_clipboard::on_browser_created(browser.as_deref(), extra_info.as_deref());
            send_renderer_pid(browser.and_then(|b| b.main_frame()));
        }

        fn on_browser_destroyed(&self, browser: Option<&mut Browser>) {
            if let Some(b) = browser {
                let id = b.identifier();
                PRINT_GATED.lock().unwrap().retain(|g| *g != id);
                notifications::on_browser_destroyed(id);
                #[cfg(not(windows))]
                {
                    prune_deferred_browser(id);
                    passkeys::on_browser_destroyed(id);
                }
                crate::host_clipboard::on_browser_destroyed(id);
            }
        }

        fn load_handler(&self) -> Option<LoadHandler> {
            #[cfg(not(windows))]
            {
                Some(HelperLoadHandler::new())
            }
            #[cfg(windows)]
            {
                None
            }
        }

        fn on_context_created(
            &self,
            browser: Option<&mut Browser>,
            frame: Option<&mut Frame>,
            context: Option<&mut V8Context>,
        ) {
            send_renderer_pid(frame.as_deref().cloned());
            lock_print(browser.as_deref(), context.as_deref());
            lockdown_extension_child_frame(browser.as_deref(), frame.as_deref(), context.as_deref());
            playback::install(browser.as_deref(), frame.as_deref(), context.as_deref());
            notifications::install(browser.as_deref(), frame.as_deref(), context.as_deref());
            // Blink invokes `on_context_created` before `InstallConditionalFeatures()`, so
            // `[SecureContext]` bridges install on `on_load_start` or the queued renderer task.
            #[cfg(not(windows))]
            enqueue_post_conditional(browser.as_deref(), frame.as_deref(), context.as_deref());
        }

        fn on_context_released(
            &self,
            _browser: Option<&mut Browser>,
            _frame: Option<&mut Frame>,
            context: Option<&mut V8Context>,
        ) {
            if let Some(ctx) = context {
                notifications::on_context_released(ctx);
                #[cfg(not(windows))]
                {
                    remove_deferred(ctx);
                    passkeys::on_context_released(ctx);
                }
                crate::host_clipboard::on_context_released(ctx);
            }
        }

        fn on_process_message_received(
            &self,
            browser: Option<&mut Browser>,
            frame: Option<&mut Frame>,
            source_process: ProcessId,
            message: Option<&mut ProcessMessage>,
        ) -> ::std::os::raw::c_int {
            if source_process != ProcessId::from(sys::cef_process_id_t::PID_BROWSER) {
                return 0;
            }
            let Some(msg) = message else { return 0 };
            let msg_name = msg.name();
            if crate::notification_gate::cef_string_eq_ascii(&msg_name, "opencode.renderer_pid_ping") {
                send_renderer_pid(frame.cloned().or_else(|| browser.and_then(|b| b.main_frame())));
                return 1;
            }
            if crate::notification_gate::cef_string_eq_ascii(&msg_name, crate::notification_gate::MSG_NOTIF_EVENT) {
                if let Some(frame) = frame.as_deref() {
                    notifications::dispatch(frame, msg);
                }
                return 1;
            }
            i32::from(crate::host_clipboard::handle_renderer_msg(frame.as_deref(), &msg_name, msg)
                || crate::selection::handle_renderer_msg(frame.as_deref(), &msg_name, Some(msg)))
        }
    }
}

wrap_app! {
    pub struct HelperCefApp;

    impl App {
        fn on_register_custom_schemes(&self, registrar: Option<&mut SchemeRegistrar>) {
            preview_scheme::register(registrar);
        }

        fn render_process_handler(&self) -> Option<RenderProcessHandler> {
            Some(HelperRenderProcessHandler::new())
        }
    }
}

pub fn new_helper_app() -> App {
    HelperCefApp::new()
}
