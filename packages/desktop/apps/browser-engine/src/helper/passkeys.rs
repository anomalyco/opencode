//! Native macOS/Linux WebAuthn fast-path refusal bridge for the CEF renderer subprocess.

use std::cell::RefCell;

use cef::rc::Rc as _;
use cef::{
    Browser, CefString, Frame, ImplBrowser, ImplFrame, ImplListValue, ImplProcessMessage,
    ImplV8Context, ImplV8Handler, ImplV8Value, V8Context, V8Handler, V8Value, WrapV8Handler, sys,
    wrap_v8_handler,
};

use super::{is_extension_tree, is_main_world, is_preview_url, is_same_context};

/// Native macOS/Linux WebAuthn fast-path refusal: CEF OSR has no WebAuthn UI dialog on these
/// platforms, so ordinary human tabs must refuse `publicKey` requests immediately with
/// `NotAllowedError` and notify the browser process (`PasskeyRefused`) without arming CDP or
/// exposing any globals on `globalThis` (#2430). Windows human tabs keep native Windows Security.
const PASSKEY_REFUSAL_JS: &str = r#"((report, refusal) => {
  const global = globalThis
  if (global.isSecureContext !== true) return false
  const proto = global.CredentialsContainer && global.CredentialsContainer.prototype
  const credential = global.PublicKeyCredential
  if (!proto) return false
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
  let wrapped = false
  const kinds = ["get", "create"]
  for (let i = 0; i < kinds.length; i++) {
    const kind = kinds[i]
    if (typeof proto[kind] === "function") {
      defineProperty(proto, kind, {
        __proto__: null,
        value: new ProxyCtor(proto[kind], { __proto__: null, apply: (target, self, args) => request(kind, target, self, args) }),
        writable: true, configurable: true, enumerable: true,
      })
      wrapped = true
    }
  }
  if (!credential) return wrapped
  const answerWith = (name, run) => {
    const original = credential[name]
    if (typeof original === "function") {
      defineProperty(credential, name, {
        __proto__: null,
        value: new ProxyCtor(original, { __proto__: null, apply: (target, self, args) => run(target, self, args) }),
        writable: true, configurable: true,
      })
      wrapped = true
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
  return wrapped
})"#;

thread_local! {
    static PASSKEY_CONTEXTS: RefCell<Vec<(i32, V8Context)>> = const { RefCell::new(Vec::new()) };
}

fn is_installed(ctx: &V8Context) -> bool {
    PASSKEY_CONTEXTS.with(|cell| {
        cell.borrow()
            .iter()
            .any(|(_, existing)| is_same_context(existing, ctx))
    })
}

pub(super) fn on_browser_destroyed(browser_id: i32) {
    PASSKEY_CONTEXTS.with(|cell| {
        cell.borrow_mut()
            .retain(|(id, ctx)| *id != browser_id && ctx.is_valid() != 0);
    });
}

pub(super) fn on_context_released(ctx: &V8Context) {
    PASSKEY_CONTEXTS.with(|cell| {
        cell.borrow_mut()
            .retain(|(_, existing)| existing.is_valid() != 0 && !is_same_context(existing, ctx));
    });
}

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

pub(super) fn install(browser: &Browser, frame: &Frame, ctx: &V8Context) {
    if ctx.is_valid() == 0
        || !is_main_world(frame, ctx)
        || is_extension_tree(Some(browser), frame)
        || is_preview_url(&CefString::from(&frame.url()).to_string())
    {
        return;
    }
    let already = is_installed(ctx);
    if already || ctx.enter() == 0 {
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
            let installed = installer
                .execute_function(None, Some(&args))
                .is_some_and(|v| v.is_bool() != 0 && v.bool_value() != 0);
            if installed && ctx.is_valid() != 0 {
                let browser_id = browser.identifier();
                PASSKEY_CONTEXTS.with(|cell| {
                    let mut list = cell.borrow_mut();
                    list.retain(|(_, existing)| existing.is_valid() != 0);
                    if !list.iter().any(|(_, existing)| is_same_context(existing, ctx)) {
                        list.push((browser_id, ctx.clone()));
                    }
                });
            }
        }
    }
    let _ = ctx.exit();
}
