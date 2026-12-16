//! Linux renderer-side `Clipboard.prototype.writeText` V8 bridge for Wayland + X11 Ozone tabs.

use std::cell::RefCell;
use std::sync::Mutex;
use std::sync::atomic::{AtomicI32, Ordering};

use cef::rc::Rc as _;
use cef::{
    Browser, CefString, CefStringUserfree, DictionaryValue, Frame, ImplBrowser,
    ImplDictionaryValue, ImplFrame, ImplListValue, ImplProcessMessage, ImplV8Context,
    ImplV8Handler, ImplV8Value, ProcessId, ProcessMessage, V8Context, V8Handler, V8Value,
    ValueType, WrapV8Handler, sys, wrap_v8_handler,
};

use super::{
    EXTRA_INFO_HOST_CLIPBOARD, MSG_CLIPBOARD_WRITE_TEXT, MSG_CLIPBOARD_WRITE_TEXT_RESULT,
};
use crate::selection::MAX_COPIED_TEXT_BYTES;

/// Zero-global tamper-resistant `Clipboard.prototype.writeText` bridge injected after
/// `InstallConditionalFeatures()` for Wayland + X11 Ozone human tabs (`#70903`, `#71608`).
///
/// Coexists with on-demand CDP `clipboard_gate_script`: if CDP later arms on the tab,
/// `clipboard_gate_script` wraps `Clipboard.prototype.writeText` on top and handles
/// `bridgeWriteText` (or rejects while `blocked == true`) without calling `target`, preventing
/// double writes while browser-process `prompts.agent_driven` still rejects cached references.
const HOST_CLIPBOARD_BRIDGE_JS: &str = r#"((bridge) => {
  "use strict"
  const global = globalThis
  if (global.isSecureContext !== true) return null
  const clipProto = global.Clipboard && global.Clipboard.prototype
  if (!clipProto || typeof clipProto.writeText !== "function") return null
  const defineProperty = Object.defineProperty, getOwnDesc = Object.getOwnPropertyDescriptor
  const getPrototypeOf = Object.getPrototypeOf
  const reflectApply = Reflect.apply, ProxyCtor = Proxy
  const PromiseCtor = Promise, promiseThen = Promise.prototype.then, promiseReject = Promise.reject
  const TypeErrorCtor = TypeError, DomExc = DOMException
  const MapCtor = Map, mapGet = Map.prototype.get, mapSet = Map.prototype.set
  const mapDel = Map.prototype.delete, mapKeys = Map.prototype.keys
  const mapSizeDesc = getOwnDesc(MapCtor.prototype, "size"), mapSizeGet = mapSizeDesc && mapSizeDesc.get
  const SetCtor = Set, setAdd = Set.prototype.add, setDel = Set.prototype.delete, setValues = Set.prototype.values
  if (typeof mapSizeGet !== "function") return null
  const strToWellFormed = String.prototype.toWellFormed, strCharCodeAt = String.prototype.charCodeAt
  const getter = (proto, prop) => {
    const d = proto ? getOwnDesc(proto, prop) : null
    return d && typeof d.get === "function" ? d.get : null
  }
  const docGet = getter(global, "document")
  const docRef = global.document
  const docHasFocus = global.Document && global.Document.prototype && global.Document.prototype.hasFocus
  const navRef = global.navigator
  const navProto = global.Navigator && global.Navigator.prototype
  const navClipGet = getter(navProto, "clipboard")
  const navPermGet = getter(navProto, "permissions")
  const userActGet = getter(navProto, "userActivation")
  const userActActiveGet = getter(global.UserActivation && global.UserActivation.prototype, "isActive")
  const permProto = global.Permissions && global.Permissions.prototype
  const origQuery = permProto && typeof permProto.query === "function" ? permProto.query : null
  const statusStateGet = getter(global.PermissionStatus && global.PermissionStatus.prototype, "state")
  const setTimeoutFn = global.setTimeout, clearTimeoutFn = global.clearTimeout
  const rejectWith = (err) => reflectApply(promiseReject, PromiseCtor, [err])
  const denied = () => new DomExc("Write permission denied.", "NotAllowedError")
  const timedOut = () => new DomExc("Clipboard write timed out.", "NotAllowedError")
  const contextClosed = () => new DomExc("Clipboard context closed.", "NotAllowedError")
  const cancelTimer = (timer) => {
    if (timer !== null && typeof clearTimeoutFn === "function") {
      try { reflectApply(clearTimeoutFn, global, [timer]) } catch {}
    }
  }
  const MAX_BYTES = 4194304
  const FAST_SAFE_UNITS = 1398101
  const REPLY_TIMEOUT_MS = 5000

  const isEligibleContext = (() => {
    try {
      if (global.isSecureContext !== true) return false
      const orig = global.origin
      if (typeof orig !== "string" || orig === "null") return false
      let cur = global
      for (let i = 0; i < 64; i++) {
        const parent = cur.parent
        if (!parent || parent === cur) return true
        if (parent.origin !== orig) return false
        cur = parent
      }
      return false
    } catch {
      return false
    }
  })()

  const utf8Bytes = (s) => {
    let n = 0
    for (let i = 0; i < s.length; i++) {
      const c = reflectApply(strCharCodeAt, s, [i])
      if (c < 0x80) n += 1
      else if (c < 0x800) n += 2
      else if (c >= 0xd800 && c <= 0xdbff && i + 1 < s.length) {
        const low = reflectApply(strCharCodeAt, s, [i + 1])
        if (low >= 0xdc00 && low <= 0xdfff) { n += 4; i++ }
        else n += 3
      } else n += 3
    }
    return n
  }

  const waiting = new MapCtor(), active = new SetCtor()
  const mapIterNext = getPrototypeOf(reflectApply(mapKeys, waiting, [])).next
  const setIterNext = getPrototypeOf(reflectApply(setValues, active, [])).next
  let next = 0

  const wrapped = new ProxyCtor(clipProto.writeText, {
    __proto__: null,
    apply(_target, self, args) {
      let ownClip = null
      try { ownClip = navClipGet && navRef ? reflectApply(navClipGet, navRef, []) : null } catch {}
      if (!ownClip || self !== ownClip) return rejectWith(new TypeErrorCtor("Illegal invocation"))
      if (args.length < 1) {
        return rejectWith(new TypeErrorCtor("Failed to execute 'writeText' on 'Clipboard': 1 argument required, but only 0 present."))
      }
      let text
      try { text = `${args[0]}` } catch (err) { return rejectWith(err) }
      if (!isEligibleContext) return rejectWith(denied())
      let focused = false
      try {
        const doc = docGet ? reflectApply(docGet, global, []) : docRef
        focused = !!(docHasFocus && doc && reflectApply(docHasFocus, doc, []))
      } catch {}
      if (!focused) return rejectWith(new DomExc("Document is not focused.", "NotAllowedError"))
      let activated = false
      if (userActGet && userActActiveGet && navRef) {
        try {
          const ua = reflectApply(userActGet, navRef, [])
          activated = !!(ua && reflectApply(userActActiveGet, ua, []))
        } catch {}
      }
      if (!activated) return rejectWith(denied())
      if (typeof strToWellFormed === "function") text = reflectApply(strToWellFormed, text, [])
      if (text.length > MAX_BYTES || (text.length > FAST_SAFE_UNITS && utf8Bytes(text) > MAX_BYTES)) {
        return rejectWith(new DomExc("Clipboard text exceeds maximum supported size.", "DataError"))
      }
      return new PromiseCtor((resolve, reject) => {
        let settled = false, reqId = 0, timer = null
        const finish = (ok, err) => {
          if (settled) return
          settled = true
          reflectApply(setDel, active, [finish])
          if (reqId !== 0) { reflectApply(mapDel, waiting, [reqId]); reqId = 0 }
          cancelTimer(timer)
          timer = null
          if (ok) resolve(undefined)
          else reject(err)
        }
        reflectApply(setAdd, active, [finish])
        if (typeof setTimeoutFn !== "function" || typeof clearTimeoutFn !== "function") {
          finish(false, denied())
          return
        }
        try {
          timer = reflectApply(setTimeoutFn, global, [() => finish(false, timedOut()), REPLY_TIMEOUT_MS])
        } catch {
          finish(false, denied())
          return
        }
        const sendAsk = () => {
          if (settled) return
          if (reflectApply(mapSizeGet, waiting, []) >= 64) {
            const first = reflectApply(mapIterNext, reflectApply(mapKeys, waiting, []), [])
            if (first && !first.done) {
              const stale = reflectApply(mapGet, waiting, [first.value])
              if (stale) stale(false, denied())
            }
          }
          next = (next % 2147483000) + 1
          reqId = next
          reflectApply(mapSet, waiting, [reqId, finish])
          try {
            if (bridge(reqId, text) !== 1) finish(false, denied())
          } catch {
            finish(false, denied())
          }
        }
        if (origQuery && navPermGet && statusStateGet && navRef) {
          try {
            const perms = reflectApply(navPermGet, navRef, [])
            if (perms) {
              reflectApply(promiseThen, reflectApply(origQuery, perms, [{ __proto__: null, name: "clipboard-write" }]), [
                (status) => {
                  if (settled) return
                  let state = ""
                  try { state = status ? reflectApply(statusStateGet, status, []) : "" } catch {}
                  if (state === "denied") finish(false, denied())
                  else sendAsk()
                },
                sendAsk,
              ])
              return
            }
          } catch {}
        }
        sendAsk()
      })
    },
  })

  defineProperty(clipProto, "writeText", {
    __proto__: null, value: wrapped, writable: true, configurable: true, enumerable: true,
  })

  return (id, code) => {
    if (id === 0) {
      for (;;) {
        const nextItem = reflectApply(setIterNext, reflectApply(setValues, active, []), [])
        if (!nextItem || nextItem.done) break
        nextItem.value(false, contextClosed())
      }
      return
    }
    const finish = reflectApply(mapGet, waiting, [id])
    if (finish) finish(code === 1, code === 2 ? contextClosed() : denied())
  }
})"#;

static HOST_CLIPBOARD_BROWSERS: Mutex<Vec<i32>> = Mutex::new(Vec::new());
static NEXT_CLIPBOARD_CTX_GEN: AtomicI32 = AtomicI32::new(1);

fn next_clipboard_ctx_gen() -> i32 {
    let g = NEXT_CLIPBOARD_CTX_GEN.fetch_add(1, Ordering::Relaxed);
    if g <= 0 { 1 } else { g }
}

fn decode_bounded_utf8_bytes(raw: &CefStringUserfree, max_bytes: usize) -> Option<String> {
    let Some(raw_ref) = Option::<&sys::_cef_string_utf16_t>::from(raw) else {
        return Some(String::new());
    };
    let borrowed = CefString::from(std::ptr::from_ref(raw_ref));
    let Some(units) = borrowed.as_slice() else {
        return Some(String::new());
    };
    if units.len() > max_bytes {
        return None;
    }
    let mut out = String::with_capacity(units.len());
    for ch in char::decode_utf16(units.iter().copied()) {
        let c = ch.unwrap_or(char::REPLACEMENT_CHARACTER);
        if out.len() + c.len_utf8() > max_bytes {
            return None;
        }
        out.push(c);
    }
    Some(out)
}

struct ClipboardContext {
    browser_id: i32,
    frame_id: String,
    ctx_gen: i32,
    ctx: V8Context,
    dispatch: V8Value,
}

thread_local! {
    static CLIPBOARD_DISPATCHERS: RefCell<Vec<ClipboardContext>> = const { RefCell::new(Vec::new()) };
}

wrap_v8_handler! {
    struct HostClipboardV8Handler {
        ctx_gen: i32,
    }

    impl V8Handler {
        fn execute(
            &self,
            _name: Option<&CefString>,
            _object: Option<&mut V8Value>,
            arguments: Option<&[Option<V8Value>]>,
            retval: Option<&mut Option<V8Value>>,
            _exception: Option<&mut CefString>,
        ) -> ::std::os::raw::c_int {
            let sent = (|| -> bool {
                let Some(args) = arguments else { return false };
                let Some(req_id) = args
                    .first()
                    .and_then(|v| v.as_ref())
                    .filter(|v| v.is_int() != 0)
                    .map(|v| v.int_value())
                    .filter(|&id| id > 0)
                else {
                    return false;
                };
                let Some(text_val) =
                    args.get(1).and_then(|v| v.as_ref()).filter(|v| v.is_string() != 0)
                else {
                    return false;
                };
                let raw = text_val.string_value();
                let Some(text) = decode_bounded_utf8_bytes(&raw, MAX_COPIED_TEXT_BYTES) else {
                    return false;
                };
                let Some(frame) = cef::v8_context_get_current_context().and_then(|c| c.frame())
                else {
                    return false;
                };
                if frame.is_valid() == 0 {
                    return false;
                }
                let Some(mut msg) = cef::process_message_create(Some(&CefString::from(
                    MSG_CLIPBOARD_WRITE_TEXT,
                ))) else {
                    return false;
                };
                let Some(list) = msg.argument_list() else {
                    return false;
                };
                list.set_int(0, self.ctx_gen);
                list.set_int(1, req_id);
                if text.is_empty() {
                    list.set_null(2);
                } else {
                    let Some(mut bin) = cef::binary_value_create(Some(text.as_bytes())) else {
                        return false;
                    };
                    list.set_binary(2, Some(&mut bin));
                }
                frame.send_process_message(ProcessId::BROWSER, Some(&mut msg));
                true
            })();
            if let Some(ret) = retval {
                *ret = cef::v8_value_create_int(i32::from(sent));
            }
            1
        }
    }
}

pub(crate) fn is_enabled(browser_id: i32) -> bool {
    let enabled = HOST_CLIPBOARD_BROWSERS.lock().unwrap().contains(&browser_id);
    enabled
}

fn is_installed(ctx: &V8Context) -> bool {
    CLIPBOARD_DISPATCHERS.with(|cell| {
        cell.borrow()
            .iter()
            .any(|e| crate::helper::is_same_context(&e.ctx, ctx))
    })
}

pub(crate) fn on_browser_created(
    browser: Option<&Browser>,
    extra_info: Option<&DictionaryValue>,
) {
    let enabled = extra_info
        .is_some_and(|d| d.bool(Some(&CefString::from(EXTRA_INFO_HOST_CLIPBOARD))) != 0);
    if let Some(b) = browser.filter(|_| enabled) {
        let id = b.identifier();
        let mut list = HOST_CLIPBOARD_BROWSERS.lock().unwrap();
        if !list.contains(&id) {
            list.push(id);
        }
    }
}

fn drain_and_reject(mut pred: impl FnMut(&ClipboardContext) -> bool) {
    let mut removed = Vec::new();
    CLIPBOARD_DISPATCHERS.with(|cell| {
        let mut list = cell.borrow_mut();
        let mut i = 0;
        while i < list.len() {
            if pred(&list[i]) { removed.push(list.swap_remove(i)); } else { i += 1; }
        }
    });
    for entry in removed {
        if entry.ctx.is_valid() == 0 || entry.ctx.enter() == 0 { continue; }
        let js_args = [cef::v8_value_create_int(0), cef::v8_value_create_int(2)];
        let _ = entry.dispatch.execute_function(None, Some(&js_args));
        let _ = entry.ctx.exit();
    }
}

pub(crate) fn on_browser_destroyed(browser_id: i32) {
    HOST_CLIPBOARD_BROWSERS.lock().unwrap().retain(|id| *id != browser_id);
    drain_and_reject(|e| e.browser_id == browser_id || e.ctx.is_valid() == 0);
}

pub(crate) fn install(browser: &Browser, frame: &Frame, ctx: &V8Context) {
    if !is_enabled(browser.identifier()) {
        return;
    }
    if ctx.is_valid() == 0
        || !crate::helper::is_main_world(frame, ctx)
        || crate::helper::is_extension_tree(Some(browser), frame)
        || crate::helper::is_preview_url(&CefString::from(&frame.url()).to_string())
    {
        return;
    }
    let already = is_installed(ctx);
    if already || ctx.enter() == 0 {
        return;
    }
    let (mut retval, mut exception) = (None, None);
    let ok = ctx.eval(
        Some(&CefString::from(HOST_CLIPBOARD_BRIDGE_JS)),
        Some(&CefString::from("opencode-host-clipboard.js")),
        1,
        Some(&mut retval),
        Some(&mut exception),
    );
    if ok != 0
        && let Some(installer) = retval.filter(|v| v.is_function() != 0)
    {
        let ctx_gen = next_clipboard_ctx_gen();
        let mut handler = HostClipboardV8Handler::new(ctx_gen);
        if let Some(bridge_fn) = cef::v8_value_create_function(
            Some(&CefString::from("writeText")),
            Some(&mut handler),
        ) {
            let args = [Some(bridge_fn)];
            if let Some(dispatch) = installer
                .execute_function(None, Some(&args))
                .filter(|v| v.is_function() != 0)
            {
                if ctx.is_valid() != 0 {
                    let browser_id = browser.identifier();
                    if is_enabled(browser_id) {
                        let frame_id = CefString::from(&frame.identifier()).to_string();
                        CLIPBOARD_DISPATCHERS.with(|cell| {
                            let mut list = cell.borrow_mut();
                            list.retain(|e| e.ctx.is_valid() != 0);
                            if !list.iter().any(|e| crate::helper::is_same_context(&e.ctx, ctx)) {
                                list.push(ClipboardContext {
                                    browser_id,
                                    frame_id,
                                    ctx_gen,
                                    ctx: ctx.clone(),
                                    dispatch,
                                });
                            }
                        });
                    }
                }
            }
        }
    }
    let _ = ctx.exit();
}

pub(crate) fn on_context_released(ctx: &V8Context) {
    drain_and_reject(|e| e.ctx.is_valid() == 0 || crate::helper::is_same_context(&e.ctx, ctx));
}

pub(crate) fn handle_renderer_msg(
    frame: Option<&Frame>,
    msg_name: &CefStringUserfree,
    msg: &ProcessMessage,
) -> bool {
    if !crate::notification_gate::cef_string_eq_ascii(msg_name, MSG_CLIPBOARD_WRITE_TEXT_RESULT)
    {
        return false;
    }
    let Some(frame) = frame else { return true };
    let Some(args) = msg.argument_list() else { return true };
    if args.size() < 3
        || args.get_type(0) != ValueType::INT
        || args.get_type(1) != ValueType::INT
        || args.get_type(2) != ValueType::BOOL
    {
        return true;
    }
    let ctx_gen = args.int(0);
    let req_id = args.int(1);
    let allowed = args.bool(2) != 0;
    let frame_id = CefString::from(&frame.identifier()).to_string();
    let found = CLIPBOARD_DISPATCHERS.with(|cell| {
        cell.borrow()
            .iter()
            .find(|e| e.frame_id == frame_id && e.ctx_gen == ctx_gen)
            .map(|e| (e.ctx.clone(), e.dispatch.clone()))
    });
    let Some((ctx, dispatch)) = found else { return true };
    if ctx.is_valid() == 0 || ctx.enter() == 0 {
        return true;
    }
    let js_args = [
        cef::v8_value_create_int(req_id),
        cef::v8_value_create_int(i32::from(allowed)),
    ];
    let _ = dispatch.execute_function(None, Some(&js_args));
    let _ = ctx.exit();
    true
}
