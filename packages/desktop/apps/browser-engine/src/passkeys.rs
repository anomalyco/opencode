//! WebAuthn / passkey gate matching official `packages/gui-plugins/src/browser/webauthn-gate.ts`,
//! plus shared internal CDP channel and execution-context tracking for per-tab security gates.
//!
//! CEF OSR draws no WebAuthn request UI:
//! - On macOS and Linux, Chromium's WebAuthn request would hang waiting for a missing UI dialog;
//!   every tab starts with `enforced = true`. The page-side fast-path refusal runs natively in
//!   CEF's renderer (`helper.rs`) so ordinary human tabs reject immediately with `NotAllowedError`
//!   and emit `PasskeyRefused` without arming CDP, while `WebAuthn.enable { enableUI: false }`
//!   enforces browser-process refusal whenever CDP/agent tools attach.
//! - On Windows, Chromium delegates WebAuthn to the system Windows Security dialog on human tabs
//!   (`native = true`, `enforced = false`), and permanently switches to `enforced = true` as soon
//!   as the tab becomes agent-driven (`OpenTab.agent_driven`, `SetAgentDriven(true)`, or agent CDP).
//!
//! All CDP commands produced inside `DevToolsMessageObserver` callbacks are returned as JSON
//! strings for `cdp_ledger.outbox` (`flush_outbox` + `Event::Pump(0)`) so CEF's non-reentrant
//! observer list is never re-entered (`base/observer_list.h:192`).

use std::collections::HashMap;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicI32, AtomicU8, AtomicU64, Ordering};

use serde::Deserialize;
use serde::de::DeserializeOwned;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

use crate::output::Output;
use crate::wire::{EngineMsg, TabSnapshot};

/// Internal CDP message ID range owned by `TabPasskeyGate` (`1_500_000_000..1_550_000_000`,
/// disjoint below `TabMediaGate` `1_550M..1_575M`, `TabClipboardGate` `1_575M..1_590M`,
/// `SW_WAKE_ID_BASE = 1_590M`, and `frame_authority::INTERNAL_ID_BASE = 1_600M`).
pub const PASSKEY_ID_BASE: i32 = 1_500_000_000;

/// Native CEF renderer-to-browser process message for macOS/Linux passkey refusal notices.
pub(crate) const MSG_PASSKEY_REFUSED: &str = "opencode.passkey_refused";
pub(crate) const PASSKEY_KIND_GET: i32 = 0;
pub(crate) const PASSKEY_KIND_CREATE: i32 = 1;

/// Exact user- and agent-facing refusal message (`webauthn-gate.ts:17-18`).
pub const PASSKEY_REFUSAL: &str = "Passkeys and security keys are not supported in this browser yet. Use another sign-in method, or sign in with your own browser and import the sign-in.";

/// Why an agent command did not run: the tab could not refuse passkeys in the browser process.
pub const PASSKEYS_UNRESTRICTED: &str = "This tab could not turn off passkeys and security keys, so agent browser tools cannot act in it. Open the page in a new tab.";

const ENABLE_IDLE: u8 = 0;
const ENABLE_PENDING: u8 = 1;
const ENABLE_ON: u8 = 2;
const ENABLE_FAILED: u8 = 3;

/// Where an agent command stands against the tab's browser-process refusal (`webauthn-gate.ts:121-127`).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum AgentGate {
    Go,
    Wait,
    Refuse,
}

static TOKEN_SEQ: AtomicU64 = AtomicU64::new(1);

fn fill_os_random(buf: &mut [u8; 16]) -> bool {
    #[cfg(windows)]
    {
        use windows::Win32::Security::Cryptography::{BCRYPT_USE_SYSTEM_PREFERRED_RNG, BCryptGenRandom};
        // SAFETY: `buf` is a valid writable 16-byte buffer and `BCRYPT_USE_SYSTEM_PREFERRED_RNG`
        // uses the OS CSPRNG without requiring an algorithm handle.
        unsafe { BCryptGenRandom(None, buf, BCRYPT_USE_SYSTEM_PREFERRED_RNG).is_ok() }
    }
    #[cfg(unix)]
    {
        use std::io::Read as _;
        std::fs::File::open("/dev/urandom").and_then(|mut f| f.read_exact(buf)).is_ok()
    }
    #[cfg(not(any(windows, unix)))]
    {
        let _ = buf;
        false
    }
}

pub fn random_token() -> String {
    let mut bytes = [0u8; 16];
    if !fill_os_random(&mut bytes) {
        let mut h = Sha256::new();
        h.update(TOKEN_SEQ.fetch_add(1, Ordering::Relaxed).to_le_bytes());
        h.update(std::process::id().to_le_bytes());
        if let Ok(d) = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH) {
            h.update(d.as_nanos().to_le_bytes());
        }
        bytes.copy_from_slice(&h.finalize()[..16]);
    }
    let mut out = String::with_capacity(33);
    out.push('_');
    for b in bytes {
        use std::fmt::Write as _;
        let _ = write!(&mut out, "{b:02x}");
    }
    out
}

pub(crate) fn js_quote(s: &str, fallback: &str) -> String {
    serde_json::to_string(s).unwrap_or_else(|_| format!("\"{fallback}\""))
}

/// Bounded internal CDP message ID allocator and JSON-RPC builder shared across per-tab gates.
pub(crate) struct CdpIdAlloc {
    base: i32,
    span: i32,
    next: AtomicI32,
}

impl CdpIdAlloc {
    pub(crate) const fn new(base: i32, span: i32) -> Self {
        Self { base, span, next: AtomicI32::new(0) }
    }

    pub(crate) fn send_id(&self, method: &str, params: Value, sid: Option<&str>) -> (i32, String) {
        let id = self.base + self.next.fetch_add(1, Ordering::Relaxed).rem_euclid(self.span);
        let mut payload = json!({ "id": id, "method": method, "params": params });
        if let Some(s) = sid.filter(|s| !s.is_empty()) {
            payload["sessionId"] = Value::String(s.to_owned());
        }
        (id, payload.to_string())
    }

    pub(crate) fn send(&self, method: &str, params: Value, sid: Option<&str>) -> String {
        self.send_id(method, params, sid).1
    }

    /// `Runtime.addBinding` — also re-sent after any `Runtime.disable`, because V8's
    /// `V8RuntimeAgentImpl::disable` clears `globalBindings` on that session (#438).
    pub(crate) fn add_binding(&self, name: &str, sid: Option<&str>) -> String {
        self.send("Runtime.addBinding", json!({ "name": name }), sid)
    }

    pub(crate) fn add_doc_script(&self, source: String, run_now: bool, sid: Option<&str>) -> (i32, String) {
        self.send_id("Page.addScriptToEvaluateOnNewDocument", json!({ "source": source, "runImmediately": run_now }), sid)
    }

    pub(crate) fn attach_pair(&self, binding: &str, source: String, sid: Option<&str>) -> Vec<String> {
        vec![self.add_binding(binding, sid), self.add_doc_script(source, true, sid).1]
    }

    pub(crate) fn remove_doc_script(&self, identifier: &str, sid: Option<&str>) -> String {
        self.send("Page.removeScriptToEvaluateOnNewDocument", json!({ "identifier": identifier }), sid)
    }

    pub(crate) fn eval(&self, expression: String, context_id: i64, sid: Option<&str>) -> String {
        self.send("Runtime.evaluate", json!({ "expression": expression, "contextId": context_id }), sid)
    }

    pub(crate) fn call_global(&self, global_fn: &str, args_js: &str, context_id: i64, sid: Option<&str>) -> String {
        self.eval(format!("globalThis[{}]?.({args_js})", js_quote(global_fn, "")), context_id, sid)
    }
}

pub(crate) fn is_context_event(method: &str) -> bool {
    matches!(
        method,
        "Target.detachedFromTarget"
            | "Runtime.executionContextCreated"
            | "Runtime.executionContextDestroyed"
            | "Runtime.executionContextsCleared"
    )
}

pub(crate) enum ContextDelta<'a> {
    Detached(&'a str),
    Created { id: i64, origin: &'a str },
    Destroyed(i64),
    Cleared,
}

/// Per-tab `(session_id, execution_context_id) -> (origin, V)` table for default V8 worlds.
#[derive(Default)]
pub(crate) struct ExecutionContextMap<V = ()>(HashMap<(String, i64), (String, V)>);

impl ExecutionContextMap<()> {
    pub(crate) fn on_event<'a>(&mut self, method: &str, params: &'a Value, sid: &str) -> Option<ContextDelta<'a>> {
        self.on_event_with(method, params, sid, |_| ())
    }
}

impl<V> ExecutionContextMap<V> {
    pub(crate) fn on_event_with<'a>(
        &mut self,
        method: &str,
        params: &'a Value,
        sid: &str,
        make: impl FnOnce(Option<&str>) -> V,
    ) -> Option<ContextDelta<'a>> {
        match method {
            "Target.detachedFromTarget" => {
                let d = params.get("sessionId").and_then(Value::as_str)?;
                self.0.retain(|(s, _), _| s != d);
                Some(ContextDelta::Detached(d))
            }
            "Runtime.executionContextCreated" => {
                let ctx = &params["context"];
                if ctx["auxData"]["isDefault"].as_bool() != Some(true) {
                    return None;
                }
                let id = ctx["id"].as_i64()?;
                let origin = ctx["origin"].as_str().unwrap_or("");
                self.0.insert((sid.to_owned(), id), (origin.to_owned(), make(ctx["auxData"]["frameId"].as_str())));
                Some(ContextDelta::Created { id, origin })
            }
            "Runtime.executionContextDestroyed" => {
                let id = params["executionContextId"].as_i64()?;
                self.0.remove(&(sid.to_owned(), id));
                Some(ContextDelta::Destroyed(id))
            }
            "Runtime.executionContextsCleared" => {
                self.0.retain(|(s, _), _| s != sid);
                Some(ContextDelta::Cleared)
            }
            _ => None,
        }
    }

    pub(crate) fn get(&self, sid: &str, ctx_id: i64) -> Option<&(String, V)> {
        self.0.get(&(sid.to_owned(), ctx_id))
    }

    pub(crate) fn non_opaque_origin(&self, sid: &str, ctx_id: i64) -> Option<String> {
        self.get(sid, ctx_id).map(|(o, _)| o.as_str()).filter(|o| !o.is_empty() && *o != "null").map(str::to_owned)
    }

    pub(crate) fn iter(&self) -> impl Iterator<Item = (&(String, i64), &str)> {
        self.0.iter().map(|(k, (o, _))| (k, o.as_str()))
    }
}

/// Decodes a private `Runtime.bindingCalled` payload for `binding_name`.
pub(crate) fn parse_binding_call<T: DeserializeOwned>(
    method: &str,
    params: &Value,
    binding_name: &str,
    max_bytes: usize,
) -> Option<Result<(i64, usize, T), ()>> {
    if method != "Runtime.bindingCalled" || params["name"].as_str() != Some(binding_name) {
        return None;
    }
    let payload = params["payload"].as_str().unwrap_or("");
    if payload.len() > max_bytes {
        return Some(Err(()));
    }
    let (Some(ctx_id), Ok(val)) = (params["executionContextId"].as_i64(), serde_json::from_str::<T>(payload)) else {
        return Some(Err(()));
    };
    Some(Ok((ctx_id, payload.len(), val)))
}

/// Builds the page-side fast-path wrapper (`webauthn-gate.ts:38-108`).
pub fn webauthn_gate_script(report: &str, answer: &str, native: bool) -> String {
    let (report_json, answer_json, refusal_json) = (js_quote(report, "_r"), js_quote(answer, "_a"), js_quote(PASSKEY_REFUSAL, ""));
    let native_js = if native { "true" } else { "false" };
    format!(
        r#"(() => {{
  const ask = globalThis[{report_json}]
  if (typeof ask !== "function") return
  delete globalThis[{report_json}]
  const proto = globalThis.CredentialsContainer && CredentialsContainer.prototype
  const credential = globalThis.PublicKeyCredential
  if (!proto) return
  const apply = Reflect.apply
  const listen = EventTarget.prototype.addEventListener
  const warn = console.warn
  const waiting = new Map()
  let next = 0
  apply(listen, globalThis, [{answer_json}, (event) => {{
    const reply = event.detail
    const resolve = Array.isArray(reply) && waiting.get(reply[0])
    if (!resolve) return
    waiting.delete(reply[0])
    resolve(reply[1] === true)
  }}])
  const refused = () => new DOMException({refusal_json}, "NotAllowedError")
  const stopped = (signal) => signal.reason ?? new DOMException("The operation was aborted.", "AbortError")
  const request = (kind, target, self, args) => {{
    const options = args[0]
    if (options === null || (typeof options !== "object" && typeof options !== "function")) return apply(target, self, args)
    let publicKey, mediation, signal
    try {{
      publicKey = options.publicKey
      mediation = options.mediation
      signal = options.signal
    }} catch (error) {{
      return Promise.reject(error)
    }}
    const fixed = Object.create(options, {{
      publicKey: {{ value: publicKey, enumerable: true }},
      mediation: {{ value: mediation, enumerable: true }},
      signal: {{ value: signal, enumerable: true }},
    }})
    const call = () => apply(target, self, [fixed, ...args.slice(1)])
    if (!publicKey) return call()
    const abortable = signal instanceof AbortSignal
    if (abortable && signal.aborted) return Promise.reject(stopped(signal))
    if (kind === "get" && mediation === "conditional")
      return new Promise((_, reject) => abortable && signal.addEventListener("abort", () => reject(stopped(signal)), {{ once: true }}))
    if (kind === "get" && mediation === "immediate") return Promise.reject(new DOMException("No passkey is available here.", "NotAllowedError"))
    const id = ++next
    const decided = {native_js} ? new Promise((resolve) => waiting.set(id, resolve)) : Promise.resolve(false)
    ask(JSON.stringify({{ id, kind }}))
    return decided.then((allowed) => {{
      if (allowed) return call()
      apply(warn, console, ["navigator.credentials." + kind + ": " + {refusal_json}])
      return Promise.reject(refused())
    }})
  }}
  const wrap = (kind) => new Proxy(proto[kind], {{ apply: (target, self, args) => request(kind, target, self, args) }})
  for (const kind of ["get", "create"])
    Object.defineProperty(proto, kind, {{ value: wrap(kind), writable: true, configurable: true, enumerable: true }})
  if (!credential) return
  const answerWith = (name, run) => {{
    const original = credential[name]
    if (typeof original === "function")
      Object.defineProperty(credential, name, {{ value: new Proxy(original, {{ apply: (target, self, args) => run(target, self, args) }}), writable: true, configurable: true }})
  }}
  answerWith("isConditionalMediationAvailable", () => Promise.resolve(false))
  if (!{native_js}) answerWith("isUserVerifyingPlatformAuthenticatorAvailable", () => Promise.resolve(false))
  const unavailable = ["conditionalGet", "conditionalCreate", "immediateGet", ...({native_js} ? [] : ["hybridTransport", "passkeyPlatformAuthenticator", "userVerifyingPlatformAuthenticator"])]
  answerWith("getClientCapabilities", (target, self, args) =>
    apply(target, self, args).then((found) => ({{ ...found, ...Object.fromEntries(unavailable.map((name) => [name, false])) }})),
  )
}})()"#
    )
}

#[derive(Deserialize)]
struct PasskeyAsk {
    id: u32,
    kind: String,
}

#[derive(Default)]
struct ContextState {
    top_frame: Option<String>,
    contexts: ExecutionContextMap<Option<String>>,
}

/// Per-tab WebAuthn / passkey gate coordinated over internal CDP.
pub struct TabPasskeyGate {
    tab_id: u64,
    native: bool,
    enforced: AtomicBool,
    enable_state: AtomicU8,
    enable_msg_id: AtomicI32,
    ended: AtomicBool,
    cdp: CdpIdAlloc,
    report: String,
    answer: String,
    state: Mutex<ContextState>,
}

impl TabPasskeyGate {
    pub fn new(tab_id: u64, initially_enforced: bool) -> Self {
        let native = cfg!(windows);
        Self {
            tab_id,
            native,
            enforced: AtomicBool::new(!native || initially_enforced),
            enable_state: AtomicU8::new(ENABLE_IDLE),
            enable_msg_id: AtomicI32::new(0),
            ended: AtomicBool::new(false),
            cdp: CdpIdAlloc::new(PASSKEY_ID_BASE, 50_000_000),
            report: random_token(),
            answer: random_token(),
            state: Mutex::new(ContextState::default()),
        }
    }

    pub fn native(&self) -> bool { self.native }

    pub fn attach_messages(&self, session_id: Option<&str>) -> Vec<String> {
        // On macOS/Linux (`!self.native`), `helper.rs` installs the fast-path refusal natively
        // in `on_context_created` so ordinary human tabs work without CDP and armed tabs avoid
        // double-wrapping `CredentialsContainer`.
        if !self.native {
            return Vec::new();
        }
        self.cdp.attach_pair(&self.report, webauthn_gate_script(&self.report, &self.answer, self.native), session_id)
    }

    pub fn binding_msg(&self, session_id: Option<&str>) -> Option<String> {
        self.native.then(|| self.cdp.add_binding(&self.report, session_id))
    }

    pub fn file_chooser_intercept_msg(&self, enabled: bool, session_id: Option<&str>) -> String {
        self.cdp.send("Page.setInterceptFileChooserDialog", json!({ "enabled": enabled, "cancel": enabled }), session_id)
    }

    /// Permanently enforces passkey refusal for this tab (`WebAuthn.enable { enableUI: false }`).
    /// Retries on macOS/Linux if a previous attempt failed; final on Windows (`chromium.ts:834-842`).
    pub fn enforce_messages(&self) -> Vec<String> {
        self.enforced.store(true, Ordering::Release);
        let from = self.enable_state.load(Ordering::Acquire);
        let send = from == ENABLE_IDLE || (from == ENABLE_FAILED && !self.native);
        if !send || self.enable_state.compare_exchange(from, ENABLE_PENDING, Ordering::AcqRel, Ordering::Acquire).is_err() {
            return Vec::new();
        }
        let method = if cfg!(debug_assertions)
            && std::env::var_os("OPENCODE_BROWSER_FAULT_WEBAUTHN_ENABLE").as_deref() == Some(std::ffi::OsStr::new("1"))
        {
            "WebAuthn.enableFault"
        } else {
            "WebAuthn.enable"
        };
        let (id, raw) = self.cdp.send_id(method, json!({ "enableUI": false }), None);
        self.enable_msg_id.store(id, Ordering::Release);
        vec![raw]
    }

    /// Handles a reply in `PASSKEY_ID_BASE..INTERNAL_ID_BASE`. Returns `true` when
    /// `WebAuthn.enable` failed on Windows (`chromium.ts:839`).
    pub fn on_reply(&self, msg_id: i32, ok: bool) -> bool {
        if self.enable_msg_id.load(Ordering::Acquire) != msg_id {
            return false;
        }
        self.enable_state.store(if ok { ENABLE_ON } else { ENABLE_FAILED }, Ordering::Release);
        !ok && self.native
    }

    pub fn agent_gate(&self) -> AgentGate {
        match self.enable_state.load(Ordering::Acquire) {
            ENABLE_ON => AgentGate::Go,
            ENABLE_PENDING => AgentGate::Wait,
            _ => AgentGate::Refuse,
        }
    }

    pub fn take_end(&self) -> bool {
        self.native && self.enable_state.load(Ordering::Acquire) == ENABLE_FAILED && !self.ended.swap(true, Ordering::AcqRel)
    }

    /// Observes a CDP event. Returns `(queued_cdp_messages, consumed)`.
    pub fn observe_event(
        &self,
        method: &str,
        params: &Value,
        session_id: Option<&str>,
        snap: &Mutex<TabSnapshot>,
        out_tx: &Output,
    ) -> (Vec<String>, bool) {
        let sid = session_id.unwrap_or("");
        if method == "Page.frameNavigated" {
            if sid.is_empty() && params["frame"]["parentId"].is_null() && let Some(id) = params["frame"]["id"].as_str() {
                self.state.lock().unwrap().top_frame = Some(id.to_owned());
            }
            return (Vec::new(), false);
        }
        if is_context_event(method) {
            let _ = self.state.lock().unwrap().contexts.on_event_with(method, params, sid, |fid| fid.map(str::to_owned));
            return (Vec::new(), false);
        }
        let Some(call) = parse_binding_call::<PasskeyAsk>(method, params, &self.report, 256) else {
            return (Vec::new(), false);
        };
        let Ok((ctx_id, _, ask)) = call else { return (Vec::new(), true) };
        if ask.id == 0 || (ask.kind != "get" && ask.kind != "create") {
            return (Vec::new(), true);
        }
        let (origin, main_frame) = {
            let st = self.state.lock().unwrap();
            let origin = st.contexts.non_opaque_origin(sid, ctx_id);
            let main_frame = sid.is_empty()
                && st.contexts.get(sid, ctx_id).and_then(|(_, fid)| fid.as_deref()).is_some_and(|fid| st.top_frame.as_deref() == Some(fid));
            (origin, main_frame)
        };
        let allowed = !self.enforced.load(Ordering::Acquire);
        if !allowed {
            let main_origin = browser_policy::destination_origin(&snap.lock().unwrap().url);
            if main_frame || (origin.is_some() && origin == main_origin) {
                let _ = out_tx.send(EngineMsg::PasskeyRefused { tab_id: self.tab_id, origin, main_frame, kind: ask.kind });
            }
        }
        let mut send = Vec::new();
        if self.native {
            let expr = format!(
                "EventTarget.prototype.dispatchEvent.call(globalThis, new CustomEvent({}, {{ detail: [{}, {allowed}] }}))",
                js_quote(&self.answer, ""),
                ask.id,
            );
            send.push(self.cdp.eval(expr, ctx_id, session_id));
        }
        (send, true)
    }
}
