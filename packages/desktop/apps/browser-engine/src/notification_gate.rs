//! A page's notifications reach the person through the app's own system notifications, as
//! official's Electron shows them (its `Notification` is the system's, under the app's name).
//!
//! The engine's own Chromium shows nothing a person sees: it has no Start-menu identity on
//! Windows and no notification rights on macOS, so `new Notification()` fired `show` and vanished.
//! The page's `Notification` and `ServiceWorkerRegistration.showNotification` therefore go through
//! a hidden CDP binding (as the media gate's `getUserMedia` does) once Chromium's own permission
//! for the site is `granted`; the engine sends them to the app as extension-style toasts under
//! `page:<tab id>`, and a toast's click or close comes back as the page's `click` / `close`.
//!
//! Like the other gates, every CDP message produced inside a `DevToolsMessageObserver` callback is
//! returned for the ledger's outbox, never sent re-entrantly.

use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering};

use serde::Deserialize;
use serde_json::Value;

use crate::passkeys::{
    CdpIdAlloc, ExecutionContextMap, is_context_event, js_quote, parse_binding_call, random_token,
};

/// Internal CDP message IDs for event answers (`1_600_000_000..1_625_000_000`, swallowed by
/// `cdp_ledger`'s internal reply check).
const NOTIFICATION_GATE_ID_BASE: i32 = 1_600_000_000;
const MAX_TRACKED: usize = 64;
const MAX_TITLE: usize = 256;
const MAX_BODY: usize = 1024;

pub fn notification_gate_script(binding: &str, answer: &str) -> String {
    let (binding_json, answer_json) = (js_quote(binding, "_b"), js_quote(answer, "_a"));
    format!(
        r#"(() => {{
  const gate = globalThis[{binding_json}]
  if (typeof gate !== "function") return
  delete globalThis[{binding_json}]
  const Original = globalThis.Notification
  if (typeof Original !== "function" || Object.getOwnPropertyDescriptor(globalThis, {answer_json})) return
  const permission = Object.getOwnPropertyDescriptor(Original, "permission").get.bind(Original)
  const live = new Map()
  let next = 0
  Object.defineProperty(globalThis, {answer_json}, {{
    value: (id, type) => {{
      const n = live.get(id)
      if (!n) return
      if (type === "close") live.delete(id)
      n.dispatchEvent(new Event(type))
    }},
  }})
  const send = (n, title, options) => {{
    const id = ++next
    live.set(id, n)
    if (live.size > {MAX_TRACKED}) live.delete(live.keys().next().value)
    gate(JSON.stringify({{ op: "show", id, title: String(title).slice(0, {MAX_TITLE}), body: String((options && options.body) || "").slice(0, {MAX_BODY}) }}))
    return id
  }}
  class Notification extends EventTarget {{
    #id = 0
    constructor(title, options = {{}}) {{
      if (!new.target) throw new TypeError("Failed to construct 'Notification': Please use the 'new' operator.")
      if (arguments.length === 0) throw new TypeError("Failed to construct 'Notification': 1 argument required, but only 0 present.")
      super()
      this.title = String(title)
      this.body = String(options.body ?? "")
      this.tag = String(options.tag ?? "")
      this.icon = String(options.icon ?? "")
      this.data = options.data ?? null
      this.onclick = this.onshow = this.onclose = this.onerror = null
      for (const type of ["click", "show", "close", "error"]) this.addEventListener(type, (e) => {{ const f = this["on" + type]; if (typeof f === "function") f.call(this, e) }})
      if (permission() !== "granted") {{
        queueMicrotask(() => this.dispatchEvent(new Event("error")))
        return
      }}
      this.#id = send(this, title, options)
      queueMicrotask(() => this.dispatchEvent(new Event("show")))
    }}
    close() {{
      if (!this.#id || !live.delete(this.#id)) return
      gate(JSON.stringify({{ op: "close", id: this.#id }}))
      this.dispatchEvent(new Event("close"))
    }}
    static get permission() {{ return permission() }}
    static get maxActions() {{ return Original.maxActions }}
    static requestPermission(callback) {{ return Original.requestPermission(callback) }}
  }}
  Object.defineProperty(globalThis, "Notification", {{ value: Notification, writable: true, configurable: true }})
  const reg = globalThis.ServiceWorkerRegistration && ServiceWorkerRegistration.prototype
  if (reg && typeof reg.showNotification === "function") {{
    const showNotification = function showNotification(title, options = {{}}) {{
      if (permission() !== "granted") return Promise.reject(new TypeError("No notification permission has been granted for this origin."))
      send(new EventTarget(), title, options)
      return Promise.resolve()
    }}
    Object.defineProperty(reg, "showNotification", {{ value: showNotification, writable: true, configurable: true, enumerable: true }})
    Object.defineProperty(reg, "getNotifications", {{ value: () => Promise.resolve([]), writable: true, configurable: true, enumerable: true }})
  }}
}})()"#
    )
}

#[derive(Deserialize)]
struct Call {
    op: String,
    id: u32,
    #[serde(default)]
    title: String,
    #[serde(default)]
    body: String,
}

pub enum NotificationEffect {
    Show { notif_id: String, origin: String, title: String, body: String },
    Close { notif_id: String },
}

#[derive(Default)]
struct State {
    contexts: ExecutionContextMap,
    shown: Vec<(String, (String, i64, u32))>,
}

pub struct TabNotificationGate {
    binding: String,
    answer: String,
    cdp: CdpIdAlloc,
    next_notif: AtomicU64,
    state: Mutex<State>,
}

impl TabNotificationGate {
    pub fn new() -> Self {
        Self {
            binding: random_token(),
            answer: random_token(),
            cdp: CdpIdAlloc::new(NOTIFICATION_GATE_ID_BASE, 25_000_000),
            next_notif: AtomicU64::new(0),
            state: Mutex::new(State::default()),
        }
    }

    pub fn attach_messages(&self, session_id: Option<&str>) -> Vec<String> {
        self.cdp.attach_pair(&self.binding, notification_gate_script(&self.binding, &self.answer), session_id)
    }

    /// `Runtime.addBinding` re-sent after any `Runtime.disable` (V8 drops `globalBindings`).
    pub fn binding_msg(&self, session_id: Option<&str>) -> String {
        self.cdp.add_binding(&self.binding, session_id)
    }

    pub fn event_msg(&self, notif_id: &str, clicked: bool) -> Option<String> {
        let (sid, ctx, page_id) = {
            let mut state = self.state.lock().unwrap();
            let at = state.shown.iter().position(|(id, _)| id == notif_id)?;
            let target = if clicked { state.shown[at].1.clone() } else { state.shown.remove(at).1 };
            if !state.contexts.contains(&target.0, target.1) {
                return None;
            }
            target
        };
        let kind = if clicked { "click" } else { "close" };
        Some(self.cdp.call_global(&self.answer, &format!("{page_id}, \"{kind}\""), ctx, Some(&sid)))
    }

    pub fn observe_event(
        &self,
        method: &str,
        params: &Value,
        session_id: Option<&str>,
    ) -> (bool, Option<NotificationEffect>) {
        let sid = session_id.unwrap_or("");
        if is_context_event(method) {
            let _ = self.state.lock().unwrap().contexts.on_event(method, params, sid);
            return (false, None);
        }
        let Some(parsed) = parse_binding_call::<Call>(method, params, &self.binding, 4096) else {
            return (false, None);
        };
        let Ok((ctx, _, call)) = parsed else { return (true, None) };
        if call.id == 0 {
            return (true, None);
        }
        let mut state = self.state.lock().unwrap();
        let Some(origin) = state.contexts.non_opaque_origin(sid, ctx) else { return (true, None) };
        let place = (sid.to_owned(), ctx, call.id);
        match call.op.as_str() {
            "show" => {
                let notif_id = (self.next_notif.fetch_add(1, Ordering::Relaxed) + 1).to_string();
                if state.shown.len() >= MAX_TRACKED {
                    state.shown.remove(0);
                }
                state.shown.push((notif_id.clone(), place));
                let title = call.title.chars().take(MAX_TITLE).collect();
                let body = call.body.chars().take(MAX_BODY).collect();
                (true, Some(NotificationEffect::Show { notif_id, origin, title, body }))
            }
            "close" => {
                let Some(at) = state.shown.iter().position(|(_, p)| *p == place) else { return (true, None) };
                (true, Some(NotificationEffect::Close { notif_id: state.shown.remove(at).0 }))
            }
            _ => (true, None),
        }
    }
}
