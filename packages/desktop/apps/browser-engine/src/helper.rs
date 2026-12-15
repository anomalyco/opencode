//! CEF subprocess handler (`HelperCefApp` + `HelperRenderProcessHandler`), shared by:
//! - Windows: `RunWinMain` in `opencode-browser-engine.dll` (launched via CEF's sandboxed `bootstrap.exe`).
//! - macOS / Linux: `opencode-browser-engine-helper` binary (macOS initializes `libcef_sandbox.dylib`
//!   before loading `Chromium Embedded Framework.framework`).
//!
//! Runs inside sandboxed renderer, GPU, and utility subprocesses: never touches the filesystem,
//! registry, sockets, or pipes directly.

use std::cell::RefCell;
use std::sync::atomic::{AtomicI32, Ordering};

use cef::rc::Rc as _;
use cef::{
    App, Browser, CefString, DictionaryValue, Frame, ImplApp, ImplBrowser, ImplDictionaryValue,
    ImplFrame, ImplListValue, ImplProcessMessage, ImplRenderProcessHandler, ImplV8Context,
    ImplV8Handler, ImplV8Value, ListValue, ProcessId, ProcessMessage, RenderProcessHandler,
    SchemeRegistrar, V8Context, V8Handler, V8Value, WrapApp, WrapRenderProcessHandler,
    WrapV8Handler, sys, wrap_app, wrap_render_process_handler, wrap_v8_handler,
};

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

/// Native Web Notification bridge factory: wraps `Notification` and
/// `ServiceWorkerRegistration.prototype.showNotification` using a private `V8Handler` closure
/// passed in by argument (zero properties added to `globalThis`), and returns the per-context
/// click/close dispatcher to Rust.
const NOTIFICATION_BRIDGE_JS: &str = r#"((bridge) => {
  const global = globalThis
  const Original = global.Notification
  if (typeof Original !== "function") return null
  const defineProperty = Object.defineProperty, getOwnDesc = Object.getOwnPropertyDescriptor
  const getPrototypeOf = Object.getPrototypeOf, isProtoOf = Object.prototype.isPrototypeOf
  const reflectApply = Reflect.apply, reflectGet = Reflect.get, ProxyCtor = Proxy
  const PromiseCtor = Promise, promiseResolve = Promise.resolve, promiseReject = Promise.reject
  const StringFn = String, stringSlice = String.prototype.slice, TypeErrorCtor = TypeError
  const EventCtor = Event, EventTargetCtor = EventTarget, queueMicrotaskFn = queueMicrotask
  const addEventListener = EventTarget.prototype.addEventListener, dispatchEvent = EventTarget.prototype.dispatchEvent
  const hasInstanceSym = Symbol.hasInstance, mapGet = Map.prototype.get, mapSet = Map.prototype.set
  const mapDelete = Map.prototype.delete, mapKeys = Map.prototype.keys
  const mapSizeDesc = getOwnDesc(Map.prototype, "size"), mapSizeGet = mapSizeDesc && mapSizeDesc.get
  const permDesc = getOwnDesc(Original, "permission")
  if (!permDesc || typeof permDesc.get !== "function" || typeof mapSizeGet !== "function") return null
  const permGet = permDesc.get, permission = () => reflectApply(permGet, Original, []), origProto = Original.prototype
  const setOwn = (obj, key, value) =>
    defineProperty(obj, key, { __proto__: null, value, writable: true, enumerable: true, configurable: true })
  const origReqPerm = typeof Original.requestPermission === "function"
    ? new ProxyCtor(Original.requestPermission, {
        __proto__: null,
        apply: (t, _self, args) => reflectApply(t, Original, args),
      })
    : Original.requestPermission
  const live = new Map()
  const mapIterNext = getPrototypeOf(reflectApply(mapKeys, live, [])).next
  const eventTypes = ["click", "show", "close", "error"]
  let next = 0
  const send = (n, titleStr, bodyStr) => {
    next = (next % 2147483000) + 1
    const id = next
    reflectApply(mapSet, live, [id, n])
    if (reflectApply(mapSizeGet, live, []) > 64) {
      const first = reflectApply(mapIterNext, reflectApply(mapKeys, live, []), [])
      if (first && !first.done) reflectApply(mapDelete, live, [first.value])
    }
    bridge("show", id, reflectApply(stringSlice, titleStr, [0, 256]), reflectApply(stringSlice, bodyStr, [0, 1024]))
    return id
  }
  class BridgeNotification extends EventTargetCtor {
    #id = 0
    constructor(title, options) {
      super()
      const opts = options && typeof options === "object" ? options : null
      const titleStr = StringFn(title)
      const bodyStr = StringFn(opts ? (opts.body ?? "") : "")
      setOwn(this, "title", titleStr)
      setOwn(this, "body", bodyStr)
      setOwn(this, "tag", StringFn(opts ? (opts.tag ?? "") : ""))
      setOwn(this, "icon", StringFn(opts ? (opts.icon ?? "") : ""))
      setOwn(this, "data", opts ? (opts.data ?? null) : null)
      setOwn(this, "onclick", null)
      setOwn(this, "onshow", null)
      setOwn(this, "onclose", null)
      setOwn(this, "onerror", null)
      for (let i = 0; i < eventTypes.length; i++) {
        const type = eventTypes[i]
        const prop = "on" + type
        reflectApply(addEventListener, this, [type, (e) => {
          const f = this[prop]
          if (typeof f === "function") reflectApply(f, this, [e])
        }])
      }
      if (permission() !== "granted") {
        reflectApply(queueMicrotaskFn, global, [() => reflectApply(dispatchEvent, this, [new EventCtor("error")])])
        return
      }
      this.#id = send(this, titleStr, bodyStr)
      reflectApply(queueMicrotaskFn, global, [() => reflectApply(dispatchEvent, this, [new EventCtor("show")])])
    }
    close() {
      if (!this.#id || !reflectApply(mapDelete, live, [this.#id])) return
      bridge("close", this.#id)
      reflectApply(dispatchEvent, this, [new EventCtor("close")])
    }
  }
  const bridgeProto = BridgeNotification.prototype
  const hasInstance = (inst) =>
    inst !== null
    && (typeof inst === "object" || typeof inst === "function")
    && (reflectApply(isProtoOf, bridgeProto, [inst]) || reflectApply(isProtoOf, origProto, [inst]))
  const Wrapped = new ProxyCtor(Original, {
    __proto__: null,
    apply() { throw new TypeErrorCtor("Failed to construct 'Notification': Please use the 'new' operator.") },
    construct(_target, args) {
      if (args.length === 0) throw new TypeErrorCtor("Failed to construct 'Notification': 1 argument required, but only 0 present.")
      return new BridgeNotification(args[0], args[1])
    },
    get(target, prop) {
      if (prop === hasInstanceSym) return hasInstance
      if (prop === "permission") return permission()
      if (prop === "requestPermission") return origReqPerm
      return reflectGet(target, prop, target)
    },
  })
  defineProperty(global, "Notification", { __proto__: null, value: Wrapped, writable: true, configurable: true })
  const reg = global.ServiceWorkerRegistration && global.ServiceWorkerRegistration.prototype
  if (reg && typeof reg.showNotification === "function") {
    const showNotification = new ProxyCtor(reg.showNotification, {
      __proto__: null,
      apply(_target, _self, args) {
        if (args.length === 0) {
          return reflectApply(promiseReject, PromiseCtor, [
            new TypeErrorCtor("Failed to execute 'showNotification' on 'ServiceWorkerRegistration': 1 argument required, but only 0 present."),
          ])
        }
        if (permission() !== "granted") {
          return reflectApply(promiseReject, PromiseCtor, [
            new TypeErrorCtor("No notification permission has been granted for this origin."),
          ])
        }
        const opts = args[1] && typeof args[1] === "object" ? args[1] : null
        send(new EventTargetCtor(), StringFn(args[0]), StringFn(opts ? (opts.body ?? "") : ""))
        return reflectApply(promiseResolve, PromiseCtor, [])
      },
    })
    defineProperty(reg, "showNotification", {
      __proto__: null, value: showNotification, writable: true, configurable: true, enumerable: true,
    })
    if (typeof reg.getNotifications === "function") {
      const getNotifications = new ProxyCtor(reg.getNotifications, {
        __proto__: null,
        apply() { return reflectApply(promiseResolve, PromiseCtor, [[]]) },
      })
      defineProperty(reg, "getNotifications", {
        __proto__: null, value: getNotifications, writable: true, configurable: true, enumerable: true,
      })
    }
  }
  return (id, type) => {
    const n = reflectApply(mapGet, live, [id])
    if (!n) return
    if (type === "close") reflectApply(mapDelete, live, [id])
    reflectApply(dispatchEvent, n, [new EventCtor(type)])
  }
})"#;

static NEXT_NOTIF_CTX_GEN: AtomicI32 = AtomicI32::new(1);

fn next_notif_ctx_gen() -> i32 {
    let g = NEXT_NOTIF_CTX_GEN.fetch_add(1, Ordering::Relaxed);
    if g <= 0 { 1 } else { g }
}

fn write_ipc_utf8(list: &ListValue, idx: usize, s: &str) {
    if s.is_empty() {
        list.set_null(idx);
    } else if let Some(mut bin) = cef::binary_value_create(Some(s.as_bytes())) {
        list.set_binary(idx, Some(&mut bin));
    }
}

struct NotifContext {
    browser_id: i32,
    frame_id: String,
    ctx_gen: i32,
    ctx: V8Context,
    dispatch: V8Value,
}

thread_local! {
    static NOTIF_DISPATCHERS: RefCell<Vec<NotifContext>> = const { RefCell::new(Vec::new()) };
}

wrap_v8_handler! {
    struct NotifV8Handler {
        ctx_gen: i32,
    }

    impl V8Handler {
        fn execute(
            &self,
            _name: Option<&CefString>,
            _object: Option<&mut V8Value>,
            arguments: Option<&[Option<V8Value>]>,
            _retval: Option<&mut Option<V8Value>>,
            _exception: Option<&mut CefString>,
        ) -> ::std::os::raw::c_int {
            let Some(args) = arguments else { return 1 };
            let Some(op) = args.first().and_then(|v| v.as_ref()).filter(|v| v.is_string() != 0) else { return 1 };
            let Some(id) = args.get(1).and_then(|v| v.as_ref()).filter(|v| v.is_int() != 0).map(|v| v.int_value()).filter(|&id| id > 0) else {
                return 1;
            };
            let op_raw = op.string_value();
            let op_code = if crate::notification_gate::cef_string_eq_ascii(&op_raw, "show") {
                crate::notification_gate::NOTIF_OP_SHOW
            } else if crate::notification_gate::cef_string_eq_ascii(&op_raw, "close") {
                crate::notification_gate::NOTIF_OP_CLOSE
            } else {
                return 1;
            };
            let Some(frame) = cef::v8_context_get_current_context()
                .and_then(|c| c.frame())
                .filter(|f| f.is_main() != 0)
            else {
                return 1;
            };
            let Some(mut msg) = cef::process_message_create(Some(&crate::notification_gate::MSG_NOTIF.into())) else {
                return 1;
            };
            if let Some(list) = msg.argument_list() {
                list.set_int(0, op_code);
                list.set_int(1, self.ctx_gen);
                list.set_int(2, id);
                if op_code == crate::notification_gate::NOTIF_OP_SHOW {
                    let str_arg = |idx: usize, max: usize| {
                        args.get(idx)
                            .and_then(|v| v.as_ref())
                            .filter(|v| v.is_string() != 0)
                            .map(|v| crate::notification_gate::decode_bounded_cef_string(&v.string_value(), max))
                            .unwrap_or_default()
                    };
                    write_ipc_utf8(&list, 3, &str_arg(2, crate::notification_gate::MAX_TITLE));
                    write_ipc_utf8(&list, 4, &str_arg(3, crate::notification_gate::MAX_BODY));
                }
                frame.send_process_message(sys::cef_process_id_t::PID_BROWSER.into(), Some(&mut msg));
            }
            1
        }
    }
}

fn install_notification_bridge(
    browser: Option<&Browser>,
    frame: Option<&Frame>,
    context: Option<&V8Context>,
) {
    let (Some(browser), Some(frame), Some(ctx)) = (browser, frame, context) else { return };
    if frame.is_main() == 0 || !is_main_world(frame, ctx) || is_extension_tree(Some(browser), frame) {
        return;
    }
    if is_preview_url(&CefString::from(&frame.url()).to_string()) {
        return;
    }
    if ctx.enter() == 0 {
        return;
    }
    // Fail closed on sandboxed main documents (`window.origin === "null"`, e.g. CSP `sandbox`
    // without `allow-same-origin` or sandboxed popups) and non-secure origins.
    let origin_ok = ctx
        .global()
        .and_then(|g| g.value_bykey(Some(&CefString::from("origin"))))
        .filter(|v| v.is_string() != 0)
        .map(|v| crate::notification_gate::decode_bounded_cef_string(&v.string_value(), 512))
        .is_some_and(|o| o != "null" && !is_preview_url(&o) && crate::prompts::is_secure_origin(&o));
    if !origin_ok {
        let _ = ctx.exit();
        return;
    }
    let (mut retval, mut exception) = (None, None);
    let ok = ctx.eval(
        Some(&CefString::from(NOTIFICATION_BRIDGE_JS)),
        Some(&CefString::from("opencode-notification-bridge.js")),
        1,
        Some(&mut retval),
        Some(&mut exception),
    );
    if ok != 0
        && let Some(installer) = retval.filter(|v| v.is_function() != 0)
    {
        let ctx_gen = next_notif_ctx_gen();
        let mut handler = NotifV8Handler::new(ctx_gen);
        if let Some(bridge_fn) = cef::v8_value_create_function(
            Some(&CefString::from("notify")),
            Some(&mut handler),
        ) {
            let args = [Some(bridge_fn)];
            if let Some(dispatch) = installer
                .execute_function(None, Some(&args))
                .filter(|v| v.is_function() != 0)
            {
                let browser_id = browser.identifier();
                let frame_id = CefString::from(&frame.identifier()).to_string();
                NOTIF_DISPATCHERS.with(|cell| {
                    let mut list = cell.borrow_mut();
                    list.retain(|e| e.ctx.is_valid() != 0);
                    list.push(NotifContext {
                        browser_id,
                        frame_id,
                        ctx_gen,
                        ctx: ctx.clone(),
                        dispatch,
                    });
                });
            }
        }
    }
    let _ = ctx.exit();
}

fn dispatch_notification_event(frame: &Frame, msg: &ProcessMessage) {
    let Some(args) = msg.argument_list() else { return };
    if args.size() < 3 {
        return;
    }
    let ctx_gen = args.int(0);
    let page_id = args.int(1);
    let clicked = args.bool(2) != 0;
    let frame_id = CefString::from(&frame.identifier()).to_string();
    let found = NOTIF_DISPATCHERS.with(|cell| {
        cell.borrow()
            .iter()
            .find(|e| e.frame_id == frame_id && e.ctx_gen == ctx_gen)
            .map(|e| (e.ctx.clone(), e.dispatch.clone()))
    });
    let Some((ctx, dispatch)) = found else { return };
    if ctx.is_valid() == 0 || ctx.enter() == 0 {
        return;
    }
    let kind = if clicked { "click" } else { "close" };
    let js_args = [
        cef::v8_value_create_int(page_id),
        cef::v8_value_create_string(Some(&CefString::from(kind))),
    ];
    let _ = dispatch.execute_function(None, Some(&js_args));
    let _ = ctx.exit();
}

/// Native macOS/Linux WebAuthn fast-path refusal: CEF OSR has no WebAuthn UI dialog on these
/// platforms, so ordinary human tabs must refuse `publicKey` requests immediately with
/// `NotAllowedError` and notify the browser process (`PasskeyRefused`) without arming CDP or
/// exposing any globals on `globalThis` (#2430). Windows human tabs keep native Windows Security.
#[cfg(not(windows))]
const PASSKEY_REFUSAL_JS: &str = r#"((report, refusal) => {
  const global = globalThis
  const proto = global.CredentialsContainer && global.CredentialsContainer.prototype
  const credential = global.PublicKeyCredential
  if (!proto) return
  const defineProperty = Object.defineProperty, getOwnDesc = Object.getOwnPropertyDescriptor
  const objectCreate = Object.create, objectKeys = Object.keys, isProtoOf = Object.prototype.isPrototypeOf
  const reflectApply = Reflect.apply, ProxyCtor = Proxy, StringFn = String, DOMExceptionCtor = DOMException
  const PromiseCtor = Promise, promiseResolve = Promise.resolve, promiseReject = Promise.reject
  const promiseThen = Promise.prototype.then
  const abortProto = global.AbortSignal ? global.AbortSignal.prototype : null
  const abortedDesc = abortProto ? getOwnDesc(abortProto, "aborted") : null
  const reasonDesc = abortProto ? getOwnDesc(abortProto, "reason") : null
  const abortedGet = abortedDesc && abortedDesc.get, reasonGet = reasonDesc && reasonDesc.get
  const addEventListener = global.EventTarget && global.EventTarget.prototype && global.EventTarget.prototype.addEventListener
  const consoleObj = global.console, warn = consoleObj && consoleObj.warn
  const resolveWith = (val) => reflectApply(promiseResolve, PromiseCtor, [val])
  const rejectWith = (err) => reflectApply(promiseReject, PromiseCtor, [err])
  const setOwn = (obj, key, value) =>
    defineProperty(obj, key, { __proto__: null, value, writable: true, enumerable: true, configurable: true })
  const isAbortSignal = (s) =>
    abortProto !== null
    && s !== null
    && (typeof s === "object" || typeof s === "function")
    && reflectApply(isProtoOf, abortProto, [s])
  const refused = () => new DOMExceptionCtor(refusal, "NotAllowedError")
  const stopped = (signal) => {
    const reason = typeof reasonGet === "function" ? reflectApply(reasonGet, signal, []) : signal.reason
    return reason ?? new DOMExceptionCtor("The operation was aborted.", "AbortError")
  }
  const request = (kind, target, self, args) => {
    const options = args[0]
    if (options === null || (typeof options !== "object" && typeof options !== "function")) return reflectApply(target, self, args)
    let publicKey, mediation, signal
    try {
      publicKey = options.publicKey
      mediation = options.mediation
      signal = options.signal
    } catch (error) {
      return rejectWith(error)
    }
    const fixed = objectCreate(options, {
      __proto__: null,
      publicKey: { __proto__: null, value: publicKey, enumerable: true },
      mediation: { __proto__: null, value: mediation, enumerable: true },
      signal: { __proto__: null, value: signal, enumerable: true },
    })
    const call = () => {
      const nextArgs = []
      setOwn(nextArgs, 0, fixed)
      for (let i = 1; i < args.length; i++) setOwn(nextArgs, i, args[i])
      return reflectApply(target, self, nextArgs)
    }
    if (!publicKey) return call()
    const abortable = isAbortSignal(signal)
    if (abortable && (typeof abortedGet === "function" ? reflectApply(abortedGet, signal, []) : signal.aborted))
      return rejectWith(stopped(signal))
    if (kind === "get" && mediation === "conditional") {
      return new PromiseCtor((_, reject) => {
        if (abortable && typeof addEventListener === "function")
          reflectApply(addEventListener, signal, ["abort", () => reject(stopped(signal)), { __proto__: null, once: true }])
      })
    }
    if (kind === "get" && mediation === "immediate")
      return rejectWith(new DOMExceptionCtor("No passkey is available here.", "NotAllowedError"))
    report(kind)
    if (typeof warn === "function")
      reflectApply(warn, consoleObj, ["navigator.credentials." + StringFn(kind) + ": " + StringFn(refusal)])
    return rejectWith(refused())
  }
  const kinds = ["get", "create"]
  for (let i = 0; i < kinds.length; i++) {
    const kind = kinds[i]
    if (typeof proto[kind] === "function") {
      defineProperty(proto, kind, {
        __proto__: null,
        value: new ProxyCtor(proto[kind], { __proto__: null, apply: (target, self, args) => request(kind, target, self, args) }),
        writable: true, configurable: true, enumerable: true,
      })
    }
  }
  if (!credential) return
  const answerWith = (name, run) => {
    const original = credential[name]
    if (typeof original === "function") {
      defineProperty(credential, name, {
        __proto__: null,
        value: new ProxyCtor(original, { __proto__: null, apply: (target, self, args) => run(target, self, args) }),
        writable: true, configurable: true,
      })
    }
  }
  answerWith("isConditionalMediationAvailable", () => resolveWith(false))
  answerWith("isUserVerifyingPlatformAuthenticatorAvailable", () => resolveWith(false))
  const unavailable = ["conditionalGet", "conditionalCreate", "immediateGet", "hybridTransport", "passkeyPlatformAuthenticator", "userVerifyingPlatformAuthenticator"]
  answerWith("getClientCapabilities", (target, self, args) =>
    reflectApply(promiseThen, reflectApply(target, self, args), [(found) => {
      const out = {}
      if (found && typeof found === "object") {
        const keys = objectKeys(found)
        for (let i = 0; i < keys.length; i++) setOwn(out, keys[i], found[keys[i]])
      }
      for (let i = 0; i < unavailable.length; i++) setOwn(out, unavailable[i], false)
      return out
    }]),
  )
})"#;

#[cfg(not(windows))]
wrap_v8_handler! {
    struct PasskeyV8Handler;

    impl V8Handler {
        fn execute(
            &self,
            _name: Option<&CefString>,
            _object: Option<&mut V8Value>,
            arguments: Option<&[Option<V8Value>]>,
            _retval: Option<&mut Option<V8Value>>,
            _exception: Option<&mut CefString>,
        ) -> ::std::os::raw::c_int {
            let Some(kind) = arguments.and_then(|a| a.first()).and_then(|v| v.as_ref()).filter(|v| v.is_string() != 0) else {
                return 1;
            };
            let kind_raw = kind.string_value();
            let kind_code = if crate::notification_gate::cef_string_eq_ascii(&kind_raw, "get") {
                crate::passkeys::PASSKEY_KIND_GET
            } else if crate::notification_gate::cef_string_eq_ascii(&kind_raw, "create") {
                crate::passkeys::PASSKEY_KIND_CREATE
            } else {
                return 1;
            };
            let Some(frame) = cef::v8_context_get_current_context().and_then(|c| c.frame()) else {
                return 1;
            };
            let Some(mut msg) = cef::process_message_create(Some(&crate::passkeys::MSG_PASSKEY_REFUSED.into())) else {
                return 1;
            };
            if let Some(list) = msg.argument_list() {
                list.set_int(0, kind_code);
                frame.send_process_message(sys::cef_process_id_t::PID_BROWSER.into(), Some(&mut msg));
            }
            1
        }
    }
}

#[cfg(not(windows))]
fn install_passkey_refusal(
    browser: Option<&Browser>,
    frame: Option<&Frame>,
    context: Option<&V8Context>,
) {
    let (Some(frame), Some(ctx)) = (frame, context) else { return };
    if !is_main_world(frame, ctx) || is_extension_tree(browser, frame) {
        return;
    }
    if ctx.enter() == 0 {
        return;
    }
    let (mut retval, mut exception) = (None, None);
    let ok = ctx.eval(
        Some(&CefString::from(PASSKEY_REFUSAL_JS)),
        Some(&CefString::from("opencode-passkey-refusal.js")),
        1,
        Some(&mut retval),
        Some(&mut exception),
    );
    if ok != 0
        && let Some(installer) = retval.filter(|v| v.is_function() != 0)
    {
        let mut handler = PasskeyV8Handler::new();
        if let Some(report_fn) = cef::v8_value_create_function(
            Some(&CefString::from("report")),
            Some(&mut handler),
        ) {
            let args = [
                Some(report_fn),
                cef::v8_value_create_string(Some(&CefString::from(crate::passkeys::PASSKEY_REFUSAL))),
            ];
            let _ = installer.execute_function(None, Some(&args));
        }
    }
    let _ = ctx.exit();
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
    if !PRINT_GATED.lock().unwrap().contains(&browser.identifier()) || ctx.enter() == 0 {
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
                NOTIF_DISPATCHERS.with(|cell| {
                    cell.borrow_mut().retain(|e| e.browser_id != id);
                });
                crate::host_clipboard::on_browser_destroyed(id);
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
            install_notification_bridge(browser.as_deref(), frame.as_deref(), context.as_deref());
            crate::host_clipboard::install(browser.as_deref(), frame.as_deref(), context.as_deref());
            #[cfg(not(windows))]
            install_passkey_refusal(browser.as_deref(), frame.as_deref(), context.as_deref());
        }

        fn on_context_released(
            &self,
            _browser: Option<&mut Browser>,
            _frame: Option<&mut Frame>,
            context: Option<&mut V8Context>,
        ) {
            if let Some(ctx) = context {
                NOTIF_DISPATCHERS.with(|cell| {
                    cell.borrow_mut().retain(|e| {
                        let mut copy = ctx.clone();
                        e.ctx.is_same(Some(&mut copy)) == 0
                    });
                });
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
                    dispatch_notification_event(frame, msg);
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
