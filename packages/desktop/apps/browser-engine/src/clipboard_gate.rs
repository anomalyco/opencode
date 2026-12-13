//! Per-tab clipboard write gate matching official `site-permissions.ts:152-157`,
//! `page-prompts.ts:453,468`, and `policy.ts:95,111,132-135` (READER-7 N5).
//!
//! Chromium's Chrome runtime auto-grants `clipboard-sanitized-write` on user activation without
//! invoking CEF's `on_show_permission_prompt`, so an agent's synthetic click (`Input.dispatch*`)
//! would let a page overwrite the person's OS clipboard via `navigator.clipboard.writeText()`,
//! `navigator.clipboard.write()`, or `document.execCommand("copy"|"cut")`.
//!
//! Parity contract:
//! - Agent-driven tabs (`agent_driven == true`, staying refused even after human takeover /
//!   `user_reclaimed`, matching official `policy.ts:132-135`) and preview tabs (`is_preview`):
//!   every page clipboard write is refused (`NotAllowedError` / `execCommand -> false` /
//!   `permissions.query({ name: "clipboard-write" }) -> "denied"`). Tabs born `agent_driven` or
//!   `is_preview` also disable `BrowserSettings.javascript_access_clipboard` &
//!   `javascript_dom_paste` in Blink C++. Capture-phase `copy`/`cut` listeners call
//!   `stopImmediatePropagation()` ONLY (never `preventDefault()`), so the person's own `Ctrl+C` /
//!   right-click Copy still copies the selected text while page `copy` listeners cannot poison
//!   `ev.clipboardData`.
//! - Human-driven tabs (`!is_preview && !agent_driven`): same-origin trustworthy contexts
//!   (`https:` or loopback) work as in Chrome; cross-origin frames and insecure origins are refused.
//! - Extension pages and popups: allowed iff the extension declared `"clipboardWrite"` in its
//!   manifest (and the tab is non-isolated, non-preview, non-agent-driven).
//! - The same script makes `window.print()` a no-op on blocked web pages (agent-driven and preview
//!   tabs; extension pages excepted): see the `print` block in `clipboard_gate_script`.
//! - Clipboard reads remain separately gated by `TabPermissionHandler::on_show_permission_prompt`
//!   (`CEF_PERMISSION_TYPE_CLIPBOARD` -> `PermissionKind::ClipboardRead`) and inherited-grant checks.

use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use serde::Deserialize;
use serde_json::Value;

use crate::passkeys::{
    CdpIdAlloc, ContextDelta, ExecutionContextMap, is_context_event, js_quote, parse_binding_call, random_token,
};

/// Internal CDP message ID range owned by `TabClipboardGate` (`1_575_000_000..1_590_000_000`,
/// strictly disjoint from `TabPasskeyGate` `1_500M..1_550M`, `TabMediaGate` `1_550M..1_575M`,
/// and `SW_WAKE_ID_BASE = 1_590M` so reply routing in `cdp_ledger` never collides).
pub const CLIPBOARD_GATE_ID_BASE: i32 = 1_575_000_000;

const MAX_WRITE_TEXT_JSON_UNITS: usize = crate::menu_extras::MAX_COPIED_TEXT_BYTES + 65_536;
const MAX_WRITE_TEXT_PAYLOAD_BYTES: usize = 3 * MAX_WRITE_TEXT_JSON_UNITS + 1024;

/// Builds `BrowserSettings` for a pane tab, permanently disabling Blink C++
/// `javascript_access_clipboard` & `javascript_dom_paste` on tabs born preview or agent-driven (N5).
pub fn browser_settings(tab_id: u64, background_color: u32, disable_js_clipboard: bool) -> cef::BrowserSettings {
    let clip = if disable_js_clipboard {
        cef::sys::cef_state_t::STATE_DISABLED
    } else {
        cef::sys::cef_state_t::STATE_DEFAULT
    };
    cef::BrowserSettings {
        windowless_frame_rate: crate::input_fps::pane_fps(tab_id),
        background_color,
        javascript_access_clipboard: clip.into(),
        javascript_dom_paste: clip.into(),
        ..Default::default()
    }
}

/// Page-side clipboard write gate injected via `Page.addScriptToEvaluateOnNewDocument`.
/// `secret` stays inside the IIFE; `answer` and `sync_fn` are non-writable/non-configurable and
/// require `tok === secret`; frame-origin and secure-context checks freeze once at boot.
pub fn clipboard_gate_script(
    binding: &str,
    answer: &str,
    sync_fn: &str,
    secret: &str,
    initial_blocked: bool,
    ext_clipboard_write: bool,
    host_clipboard: bool,
) -> String {
    let (binding_json, answer_json) = (js_quote(binding, "_cb"), js_quote(answer, "_ca"));
    let (sync_json, secret_json) = (js_quote(sync_fn, "_cs"), js_quote(secret, "_ck"));
    let (init_js, ext_js, bridge_js) = (initial_blocked, ext_clipboard_write, host_clipboard);
    let max_write = crate::menu_extras::MAX_COPIED_TEXT_BYTES;
    let max_write_json = MAX_WRITE_TEXT_JSON_UNITS;
    format!(
        r#"(() => {{
  "use strict"
  const secret = {secret_json}
  const ask = globalThis[{binding_json}]
  if (typeof ask === "function") {{
    try {{ delete globalThis[{binding_json}] }} catch {{}}
  }}
  if (Object.getOwnPropertyDescriptor(globalThis, {sync_json})) {{
    try {{ globalThis[{sync_json}]({init_js}, {ext_js}, secret) }} catch {{}}
    return
  }}
  const apply = Reflect.apply
  const reflectGet = Reflect.get
  const define = Object.defineProperty
  const ProxyCtor = Proxy
  const getter = (proto, prop) => proto && Object.getOwnPropertyDescriptor(proto, prop)?.get
  const StringCtor = String, TypeErrorCtor = TypeError, jsonStringify = JSON.stringify
  const fnBind = Function.prototype.bind
  const strToLower = String.prototype.toLowerCase, strSlice = String.prototype.slice, strToWellFormed = String.prototype.toWellFormed
  const docHasFocus = globalThis.Document && Document.prototype.hasFocus, docRef = globalThis.document, navRef = globalThis.navigator
  const navProto = globalThis.Navigator && Navigator.prototype
  const navClipGet = getter(navProto, "clipboard"), navPermGet = getter(navProto, "permissions"), userActGet = getter(navProto, "userActivation")
  const userActActiveGet = getter(globalThis.UserActivation && UserActivation.prototype, "isActive")
  const permProto = globalThis.Permissions && Permissions.prototype
  const origQuery = permProto && typeof permProto.query === "function" ? permProto.query : null
  const statusProto = globalThis.PermissionStatus && PermissionStatus.prototype
  const statusNameGetter = getter(statusProto, "name"), statusStateGetter = getter(statusProto, "state")
  const bridgeHost = {bridge_js}
  const MapCtor = Map
  const mapGet = Map.prototype.get
  const mapSet = Map.prototype.set
  const mapDel = Map.prototype.delete
  const PromiseCtor = Promise
  const promiseThen = Promise.prototype.then
  const promiseReject = Promise.reject.bind(Promise)
  const DomExc = DOMException
  const addListener = EventTarget.prototype.addEventListener
  const stopImm = Event.prototype.stopImmediatePropagation
  const waiting = new MapCtor()
  let next = 0
  let blocked = {init_js}
  let extWriteAllowed = {ext_js}
  const denied = () => new DomExc("Write permission denied.", "NotAllowedError")

  // Freeze frame-origin and secure-context checks ONCE at document boot (before page JS can
  // redefine configurable `window.isSecureContext` or `[Replaceable]` `window.origin`).
  const isSameOriginTop = (() => {{
    try {{
      if (globalThis.top === globalThis) return true
      return globalThis.top.origin === globalThis.origin && globalThis.origin !== "null"
    }} catch {{
      return false
    }}
  }})()

  const isExtPage = (() => {{
    try {{
      return !!(globalThis.location && globalThis.location.protocol === "chrome-extension:")
    }} catch {{
      return false
    }}
  }})()

  const isSecureWeb = (() => {{
    try {{
      return !isExtPage && globalThis.isSecureContext === true
    }} catch {{
      return false
    }}
  }})()

  define(globalThis, {answer_json}, {{
    value: (id, allowed, tok) => {{
      if (tok !== secret) return
      const resolve = apply(mapGet, waiting, [id])
      if (!resolve) return
      apply(mapDel, waiting, [id])
      resolve(allowed === true)
    }},
    writable: false,
    configurable: false,
    enumerable: false,
  }})

  define(globalThis, {sync_json}, {{
    value: (nextBlocked, nextExtAllowed, tok) => {{
      if (tok !== secret) return
      blocked = nextBlocked === true
      if (typeof nextExtAllowed === "boolean") extWriteAllowed = nextExtAllowed
    }},
    writable: false,
    configurable: false,
    enumerable: false,
  }})

  const canWriteSync = () => !blocked && isSameOriginTop && (isExtPage ? extWriteAllowed : isSecureWeb)

  const bridgeWriteText = (self, args) => {{
    let ownClip = null
    try {{ ownClip = navClipGet && navRef ? apply(navClipGet, navRef, []) : null }} catch {{}}
    if (!ownClip || self !== ownClip) return promiseReject(new TypeErrorCtor("Illegal invocation"))
    if (!canWriteSync() || typeof ask !== "function") return promiseReject(denied())
    if (args.length < 1) return promiseReject(new TypeErrorCtor("Failed to execute 'writeText' on 'Clipboard': 1 argument required, but only 0 present."))
    let text
    try {{ text = `${{args[0]}}` }} catch (err) {{ return promiseReject(err) }}
    let focused = false
    try {{ focused = !!(docHasFocus && docRef && apply(docHasFocus, docRef, [])) }} catch {{}}
    if (!focused) return promiseReject(new DomExc("Document is not focused.", "NotAllowedError"))
    let activated = isExtPage
    if (!activated && userActGet && userActActiveGet && navRef) {{
      try {{ const ua = apply(userActGet, navRef, []); activated = !!(ua && apply(userActActiveGet, ua, [])) }} catch {{}}
    }}
    if (!activated) return promiseReject(denied())
    if (text.length > {max_write}) text = apply(strSlice, text, [0, {max_write}])
    if (strToWellFormed) text = apply(strToWellFormed, text, [])
    const textJson = jsonStringify(text)
    if (typeof textJson !== "string" || textJson.length > {max_write_json}) {{
      return promiseReject(new DomExc("Clipboard text exceeds maximum supported size.", "DataError"))
    }}
    const sendAsk = () => {{
      const p = new PromiseCtor((resolve) => {{
        const id = ++next
        apply(mapSet, waiting, [id, resolve])
        try {{ ask('{{"id":' + id + ',"text":' + textJson + '}}') }} catch (e) {{ apply(mapDel, waiting, [id]); throw e }}
      }})
      return apply(promiseThen, p, [(allowed) => (allowed ? undefined : promiseReject(denied()))])
    }}
    if (!isExtPage && origQuery && navPermGet && statusStateGetter && navRef) {{
      try {{
        const perms = apply(navPermGet, navRef, [])
        if (perms) {{
          return apply(promiseThen, apply(origQuery, perms, [{{ name: "clipboard-write" }}]), [
            (status) => {{
              let state = ""
              try {{ state = status ? apply(statusStateGetter, status, []) : "" }} catch {{}}
              return state === "denied" ? promiseReject(denied()) : sendAsk()
            }},
            sendAsk,
          ])
        }}
      }} catch {{}}
    }}
    return sendAsk()
  }}

  const clipProto = globalThis.Clipboard && Clipboard.prototype
  if (clipProto) {{
    for (const name of ["writeText", "write"]) {{
      const orig = clipProto[name]
      if (typeof orig !== "function") continue
      const wrapped = new ProxyCtor(orig, {{
        apply(target, self, args) {{
          if (bridgeHost && name === "writeText") return bridgeWriteText(self, args)
          if (!canWriteSync() || typeof ask !== "function") return promiseReject(denied())
          const p = new PromiseCtor((resolve) => {{
            const id = ++next
            apply(mapSet, waiting, [id, resolve])
            ask('{{"id":' + id + '}}')
          }})
          return apply(promiseThen, p, [
            (allowed) => (allowed ? apply(target, self, args) : promiseReject(denied())),
          ])
        }},
      }})
      define(clipProto, name, {{ value: wrapped, writable: true, configurable: true, enumerable: true }})
    }}
  }}

  const docProto = globalThis.Document && Document.prototype
  if (docProto && typeof docProto.execCommand === "function") {{
    const origExec = docProto.execCommand
    const wrappedExec = new ProxyCtor(origExec, {{
      apply(target, self, args) {{
        let cmd = ""
        try {{
          cmd = apply(strToLower, StringCtor(args[0] ?? ""), [])
        }} catch {{
          return false
        }}
        if ((cmd === "copy" || cmd === "cut") && !canWriteSync()) {{
          return false
        }}
        return apply(target, self, args)
      }},
    }})
    define(docProto, "execCommand", {{ value: wrappedExec, writable: true, configurable: true, enumerable: true }})
  }}

  // Block page `copy`/`cut` listeners from hijacking `ev.clipboardData` while blocked, WITHOUT
  // calling `preventDefault()` so the person's own Ctrl+C / right-click Copy still copies selection.
  for (const evName of ["copy", "cut"]) {{
    apply(addListener, globalThis, [
      evName,
      (ev) => {{
        if (!canWriteSync()) {{
          try {{ apply(stopImm, ev, []) }} catch {{}}
        }}
      }},
      true,
    ])
  }}

  // Print (WS-1): on the same tabs a page's `print()` does nothing, in every frame this script
  // reaches (new documents and `about:blank` child frames alike). Its native dialog stops the whole
  // engine until a person closes it, and on these tabs nobody may be there. `print` is an own
  // property of each window (no prototype copy to recover), redefined non-writable and
  // non-configurable before page JS runs. Extension pages keep printing. The browser's own print
  // command is refused in the engine (`tab_client::TabCommandHandler`). Tabs born gated were locked
  // already in the renderer (`opencode_browser_engine_helper::lock_print`, no longer configurable):
  // this covers a tab that becomes gated later.
  const origPrint = globalThis.print
  const printDesc = Object.getOwnPropertyDescriptor(globalThis, "print")
  if (typeof origPrint === "function" && printDesc && printDesc.configurable) {{
    define(globalThis, "print", {{
      value: new ProxyCtor(origPrint, {{
        apply(target, self, args) {{
          if (blocked && !isExtPage) return undefined
          return apply(target, self, args)
        }},
      }}),
      writable: false,
      configurable: false,
      enumerable: true,
    }})
  }}

  if (permProto && origQuery) {{
    const wrappedQuery = new ProxyCtor(origQuery, {{
      apply(target, self, args) {{
        let name = ""
        try {{
          name = args[0] && typeof args[0] === "object" ? StringCtor(args[0].name ?? "") : ""
        }} catch {{}}
        return apply(promiseThen, apply(target, self, args), [
          (status) => {{
            let resolvedName = ""
            if (status && statusNameGetter) {{
              try {{ resolvedName = apply(statusNameGetter, status, []) }} catch {{}}
            }}
            const isClipWrite = name === "clipboard-write" || resolvedName === "clipboard-write" || resolvedName === "clipboard_write"
            if (!isClipWrite || canWriteSync()) return status
            return new ProxyCtor(status, {{
              get(t, prop) {{
                if (prop === "state") return "denied"
                const v = reflectGet(t, prop, t)
                return typeof v === "function" ? apply(fnBind, v, [t]) : v
              }},
            }})
          }},
        ])
      }},
    }})
    define(permProto, "query", {{ value: wrappedQuery, writable: true, configurable: true, enumerable: true }})
  }}
}})()"#
    )
}

#[derive(Deserialize)]
struct Ask {
    id: u32,
    #[serde(default)]
    text: Option<String>,
}

/// A pending async `navigator.clipboard.write{Text}` call awaiting the browser-process verdict.
pub struct ClipboardAsk {
    pub origin: Option<String>,
    /// `Some` when `writeText()` is routed to the host clipboard (Wayland + X11 Ozone, #2711).
    pub text: Option<String>,
    pub allow_msg: String,
    pub deny_msg: String,
}

#[derive(Default)]
struct ContextState {
    contexts: ExecutionContextMap,
    sessions: HashSet<String>,
    script_ids: HashMap<String, String>,
    pending_adds: HashMap<i32, (String, u64)>,
}

/// A new tab's `(initial URL, address-bar URL)`, holding `url` on `about:blank` for agent-driven
/// web tabs until the root session's gate script is confirmed (#643 first-load race).
pub fn first_load_urls(
    agent_driven: bool,
    context_defers: bool,
    extension_url: bool,
    url: &str,
    hold: &mut Option<String>,
) -> (String, String) {
    *hold = (agent_driven && !context_defers && !extension_url && !url.trim().eq_ignore_ascii_case("about:blank"))
        .then(|| url.to_owned());
    let init = if context_defers || hold.is_some() { "about:blank" } else { url };
    (init.to_owned(), hold.as_deref().unwrap_or(init).to_owned())
}

pub struct TabClipboardGate {
    pass_through_popup: bool,
    host_clipboard: bool,
    is_preview: bool,
    blocked: AtomicBool,
    focused: AtomicBool,
    ext_clipboard_write_ids: Arc<Mutex<HashSet<String>>>,
    generation: AtomicU64,
    binding: String,
    answer: String,
    sync_fn: String,
    secret_json: String,
    secret: String,
    cdp: CdpIdAlloc,
    state: Mutex<ContextState>,
    first_load: Mutex<Option<String>>,
    /// True once the root `Page.addScriptToEvaluateOnNewDocument` registration has completed
    /// (whether it succeeded or failed), so deferred loads never wait forever for a finished reply.
    script_reg_settled: AtomicBool,
}

impl TabClipboardGate {
    pub fn new(
        is_popup: bool,
        is_preview: bool,
        agent_driven: bool,
        initial_ext_cw: bool,
        host_clipboard: bool,
        ext_clipboard_write_ids: Arc<Mutex<HashSet<String>>>,
        first_load: Option<String>,
    ) -> Self {
        let pass_through_popup = !host_clipboard && is_popup && initial_ext_cw && !is_preview && !agent_driven;
        let initially_blocked = !pass_through_popup && (is_preview || agent_driven || (is_popup && !initial_ext_cw));
        let secret = random_token();
        Self {
            pass_through_popup,
            host_clipboard,
            is_preview,
            blocked: AtomicBool::new(initially_blocked),
            focused: AtomicBool::new(false),
            ext_clipboard_write_ids,
            generation: AtomicU64::new(0),
            binding: random_token(),
            answer: random_token(),
            sync_fn: random_token(),
            secret_json: js_quote(&secret, ""),
            secret,
            cdp: CdpIdAlloc::new(CLIPBOARD_GATE_ID_BASE, 15_000_000),
            state: Mutex::new(ContextState::default()),
            first_load: Mutex::new(first_load),
            script_reg_settled: AtomicBool::new(false),
        }
    }

    pub fn replace_held_first_load(&self, url: &str) -> bool {
        let mut held = self.first_load.lock().unwrap();
        if held.is_none() {
            return false;
        }
        if self.script_reg_settled.load(Ordering::Acquire) {
            *held = None;
            return false;
        }
        *held = Some(url.to_owned());
        true
    }

    pub fn hold_until_root_armed(&self, agent_driven: bool, url: &str) -> bool {
        if !agent_driven
            || self.script_reg_settled.load(Ordering::Acquire)
            || url.trim().eq_ignore_ascii_case("about:blank")
        {
            return false;
        }
        let mut held = self.first_load.lock().unwrap();
        if self.script_reg_settled.load(Ordering::Acquire) {
            return false;
        }
        *held = Some(url.to_owned());
        true
    }

    pub fn has_ready_first_load(&self) -> bool {
        self.script_reg_settled.load(Ordering::Acquire) && self.first_load.lock().unwrap().is_some()
    }

    pub fn take_first_load(&self) -> Option<String> {
        self.script_reg_settled.load(Ordering::Acquire).then(|| self.first_load.lock().unwrap().take()).flatten()
    }

    /// Marks root clipboard-gate script registration settled when observer attachment or CDP send
    /// fails so deferred initial loads never wait indefinitely.
    pub fn mark_script_reg_settled(&self) {
        self.script_reg_settled.store(true, Ordering::Release);
    }

    /// Preserves a popped `first_load` URL when scheduling its navigation fails so it is never
    /// silently discarded.
    pub fn restore_first_load(&self, url: String) {
        let mut held = self.first_load.lock().unwrap();
        if held.is_none() {
            *held = Some(url);
        }
    }

    pub fn set_focused(&self, focused: bool) { self.focused.store(focused, Ordering::Release); }
    pub fn is_focused(&self) -> bool { self.focused.load(Ordering::Acquire) }

    pub fn ext_has_clipboard_write(&self, ext_id: &str) -> bool {
        self.ext_clipboard_write_ids.lock().unwrap().contains(ext_id)
    }

    fn add_script_msg(&self, session_id: Option<&str>, blocked: bool, epoch: u64, run_now: bool) -> String {
        let source = clipboard_gate_script(&self.binding, &self.answer, &self.sync_fn, &self.secret, blocked, false, self.host_clipboard);
        let (id, msg) = self.cdp.add_doc_script(source, run_now, session_id);
        let sid = session_id.unwrap_or("").to_owned();
        let mut st = self.state.lock().unwrap();
        st.sessions.insert(sid.clone());
        st.pending_adds.insert(id, (sid, epoch));
        msg
    }

    fn sync_msg(&self, blocked: bool, ext_ok: bool, context_id: i64, session_id: Option<&str>) -> String {
        self.cdp.call_global(&self.sync_fn, &format!("{blocked}, {ext_ok}, {}", self.secret_json), context_id, session_id)
    }

    fn ext_ok_for_origin(&self, origin: &str) -> bool {
        crate::extensions::manifest::extension_id_from_url(origin).is_some_and(|id| self.ext_has_clipboard_write(id))
    }

    fn answer_msg(&self, ask_id: u32, allowed: bool, context_id: i64, session_id: Option<&str>) -> String {
        self.cdp.call_global(&self.answer, &format!("{ask_id}, {allowed}, {}", self.secret_json), context_id, session_id)
    }

    pub fn attach_messages(&self, session_id: Option<&str>) -> Vec<String> {
        if self.pass_through_popup {
            return Vec::new();
        }
        vec![
            self.cdp.add_binding(&self.binding, session_id),
            self.add_script_msg(session_id, self.blocked.load(Ordering::Acquire), self.generation.load(Ordering::Acquire), true),
        ]
    }

    /// `Runtime.addBinding` re-sent after any `Runtime.disable` (V8 drops `globalBindings`).
    pub fn binding_msg(&self, session_id: Option<&str>) -> Option<String> {
        (!self.pass_through_popup).then(|| self.cdp.add_binding(&self.binding, session_id))
    }

    /// Updates sticky `is_preview || agent_driven` state (`policy.ts:132-135`), syncing all live
    /// contexts and rotating `Page.addScriptToEvaluateOnNewDocument` per session.
    pub fn set_blocked_messages(&self, next_blocked: bool) -> Vec<String> {
        if self.pass_through_popup {
            return Vec::new();
        }
        let prev = self.blocked.load(Ordering::Acquire);
        let effective = prev || self.is_preview || next_blocked;
        if prev == effective {
            return Vec::new();
        }
        self.blocked.store(effective, Ordering::Release);
        let epoch = self.generation.fetch_add(1, Ordering::AcqRel) + 1;
        let (contexts, sessions, old_scripts): (Vec<(String, i64, String)>, Vec<String>, Vec<(String, String)>) = {
            let mut st = self.state.lock().unwrap();
            (
                st.contexts.iter().map(|((s, id), o)| (s.clone(), *id, o.to_owned())).collect(),
                st.sessions.iter().cloned().collect(),
                st.script_ids.drain().collect(),
            )
        };
        let mut out = Vec::with_capacity(contexts.len() + sessions.len() + old_scripts.len());
        for (sid, ctx_id, origin) in contexts {
            out.push(self.sync_msg(effective, self.ext_ok_for_origin(&origin), ctx_id, Some(&sid)));
        }
        for (sid, ident) in old_scripts {
            out.push(self.cdp.remove_doc_script(&ident, Some(&sid)));
        }
        for sid in sessions {
            out.push(self.add_script_msg(Some(&sid), effective, epoch, false));
        }
        out
    }

    /// Updates ONLY contexts whose recorded origin belongs to `ext_id` (`#643-B4`).
    pub fn sync_ext_contexts_for(&self, ext_id: &str, ext_allowed: bool) -> Vec<String> {
        if self.pass_through_popup {
            return Vec::new();
        }
        let blocked = self.blocked.load(Ordering::Acquire);
        let matching: Vec<(String, i64)> = {
            let st = self.state.lock().unwrap();
            st.contexts
                .iter()
                .filter(|(_, origin)| crate::extensions::manifest::extension_id_from_url(origin) == Some(ext_id))
                .map(|(k, _)| k.clone())
                .collect()
        };
        matching.into_iter().map(|(sid, ctx_id)| self.sync_msg(blocked, ext_allowed, ctx_id, Some(&sid))).collect()
    }

    pub fn on_reply(&self, msg_id: i32, ok: bool, body: Option<&Value>) -> Option<String> {
        let pending = self.state.lock().unwrap().pending_adds.remove(&msg_id);
        let Some((sid, epoch)) = pending else {
            return None;
        };
        let is_root = sid.is_empty();
        if !ok {
            if is_root {
                self.script_reg_settled.store(true, Ordering::Release);
            }
            return None;
        }
        let Some(ident) = body.and_then(|v| v.get("identifier")).and_then(Value::as_str).map(str::to_owned) else {
            if is_root {
                self.script_reg_settled.store(true, Ordering::Release);
            }
            return None;
        };
        if epoch < self.generation.load(Ordering::Acquire) {
            return Some(self.cdp.remove_doc_script(&ident, Some(&sid)));
        }
        let replaced = {
            let mut st = self.state.lock().unwrap();
            if !st.sessions.contains(&sid) {
                if is_root {
                    self.script_reg_settled.store(true, Ordering::Release);
                }
                return None;
            }
            st.script_ids.insert(sid.clone(), ident)
        };
        if is_root {
            self.script_reg_settled.store(true, Ordering::Release);
        }
        replaced.map(|old| self.cdp.remove_doc_script(&old, Some(&sid)))
    }

    pub fn observe_event(
        &self,
        method: &str,
        params: &Value,
        session_id: Option<&str>,
    ) -> (bool, Vec<String>, Option<ClipboardAsk>) {
        if self.pass_through_popup {
            return (false, Vec::new(), None);
        }
        let sid = session_id.unwrap_or("");
        if is_context_event(method) {
            let mut sync = Vec::new();
            let mut st = self.state.lock().unwrap();
            match st.contexts.on_event(method, params, sid) {
                Some(ContextDelta::Detached(detached)) => {
                    st.sessions.remove(detached);
                    st.script_ids.remove(detached);
                    st.pending_adds.retain(|_, (s, _)| s != detached);
                }
                Some(ContextDelta::Created { id, origin }) => {
                    drop(st);
                    let is_ext_ctx = crate::extensions::manifest::is_extension_scheme(origin);
                    if is_ext_ctx || self.generation.load(Ordering::Acquire) > 0 {
                        let ext_ok = is_ext_ctx && self.ext_ok_for_origin(origin);
                        sync.push(self.sync_msg(self.blocked.load(Ordering::Acquire), ext_ok, id, session_id));
                    }
                }
                _ => {}
            }
            return (false, sync, None);
        }
        let max_len = if self.host_clipboard { MAX_WRITE_TEXT_PAYLOAD_BYTES } else { 128 };
        let Some(call) = parse_binding_call::<Ask>(method, params, &self.binding, max_len) else {
            return (false, Vec::new(), None);
        };
        let Ok((ctx_id, raw_len, ask)) = call else { return (true, Vec::new(), None) };
        if ask.id == 0 || (ask.text.is_some() && !self.host_clipboard) || (ask.text.is_none() && raw_len > 128) {
            return (true, Vec::new(), None);
        }
        let text = ask.text.map(|t| crate::menu_extras::truncate_utf8(&t, crate::menu_extras::MAX_COPIED_TEXT_BYTES));
        let origin = {
            let st = self.state.lock().unwrap();
            st.contexts.non_opaque_origin(sid, ctx_id)
        };
        let (allow_msg, deny_msg) = (self.answer_msg(ask.id, true, ctx_id, session_id), self.answer_msg(ask.id, false, ctx_id, session_id));
        (true, Vec::new(), Some(ClipboardAsk { origin, text, allow_msg, deny_msg }))
    }
}
