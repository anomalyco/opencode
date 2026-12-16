//! Native Web Notification bridge for the CEF renderer subprocess.

use std::cell::RefCell;
use std::sync::atomic::{AtomicI32, Ordering};

use cef::rc::Rc as _;
use cef::{
    Browser, CefString, Frame, ImplBrowser, ImplFrame, ImplListValue, ImplProcessMessage,
    ImplV8Context, ImplV8Handler, ImplV8Value, ListValue, ProcessMessage, V8Context, V8Handler,
    V8Value, WrapV8Handler, sys, wrap_v8_handler,
};

use super::{is_extension_tree, is_main_world, is_preview_url, is_same_context};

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

pub(super) fn on_browser_destroyed(browser_id: i32) {
    NOTIF_DISPATCHERS.with(|cell| {
        cell.borrow_mut()
            .retain(|e| e.browser_id != browser_id && e.ctx.is_valid() != 0);
    });
}

pub(super) fn on_context_released(ctx: &V8Context) {
    NOTIF_DISPATCHERS.with(|cell| {
        cell.borrow_mut()
            .retain(|e| e.ctx.is_valid() != 0 && !is_same_context(&e.ctx, ctx));
    });
}

pub(super) fn install(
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

pub(super) fn dispatch(frame: &Frame, msg: &ProcessMessage) {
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
