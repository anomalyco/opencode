//! Browser Service Worker fallback (`ServiceWorkerRegistration.showNotification`) for platforms
//! where page-level `new Notification(...)` throws `TypeError` (such as Android Chrome and iOS
//! PWAs), plus a listener forwarding `NOTIFICATION_CLICK` messages from `sw.js` into
//! `opencode-feature-notifications`.

#[cfg(rune_wasm_split)]
use std::cell::Cell;
use std::cell::RefCell;
use std::collections::HashMap;
use std::sync::Once;

use js_sys::{Array, Promise};
use opencode_kit::async_task::spawn_async;
use wasm_bindgen::closure::Closure;
use wasm_bindgen::prelude::wasm_bindgen;
use wasm_bindgen::{JsCast, JsValue};
use wasm_bindgen_futures::JsFuture;

const MAX_INFO_ENTRIES: usize = 16;
const MAX_FIELD_LEN: usize = 256;
const MAX_PENDING_POSTS: usize = 256;

#[derive(Clone, Copy, PartialEq, Eq)]
enum PendingEntry {
    Active(u64),
    Cancelled(u64),
}

#[derive(Default)]
struct PendingPosts {
    next_gen: u64,
    by_key: HashMap<String, PendingEntry>,
}

impl PendingPosts {
    fn start(&mut self, id: &str) -> (String, u64) {
        self.next_gen = self.next_gen.wrapping_add(1).max(1);
        let gen_id = self.next_gen;
        let key = if id.is_empty() {
            format!("\0{gen_id}")
        } else {
            id.to_owned()
        };
        if self.by_key.len() >= MAX_PENDING_POSTS && !self.by_key.contains_key(&key) {
            if let Some(oldest) = self
                .by_key
                .iter()
                .min_by_key(|&(_, entry)| match *entry {
                    PendingEntry::Active(g) | PendingEntry::Cancelled(g) => g,
                })
                .map(|(k, _)| k.clone())
            {
                self.by_key.remove(&oldest);
            }
        }
        self.by_key
            .insert(key.clone(), PendingEntry::Active(gen_id));
        (key, gen_id)
    }

    fn cancel(&mut self, id: &str) {
        if let Some(entry) = self.by_key.get_mut(id)
            && let PendingEntry::Active(gen_id) = *entry
        {
            *entry = PendingEntry::Cancelled(gen_id);
        }
    }

    fn is_active(&self, key: &str, gen_id: u64) -> bool {
        self.by_key.get(key) == Some(&PendingEntry::Active(gen_id))
    }

    fn was_cancelled(&self, key: &str, gen_id: u64) -> bool {
        self.by_key.get(key) == Some(&PendingEntry::Cancelled(gen_id))
    }

    fn finish(&mut self, key: &str, gen_id: u64) {
        if matches!(
            self.by_key.get(key),
            Some(&PendingEntry::Active(g) | &PendingEntry::Cancelled(g)) if g == gen_id
        ) {
            self.by_key.remove(key);
        }
    }
}

#[cfg(rune_wasm_split)]
type ClickHandler = fn(String, Vec<(String, String)>);

thread_local! {
    static PENDING: RefCell<PendingPosts> = RefCell::new(PendingPosts::default());
    #[cfg(rune_wasm_split)]
    static CLICK_HANDLER: Cell<Option<ClickHandler>> = const { Cell::new(None) };
}

#[cfg(rune_wasm_split)]
pub(super) fn set_click_handler(handler: Option<ClickHandler>) {
    CLICK_HANDLER.set(handler);
}

struct PendingGuard {
    key: String,
    gen_id: u64,
}

impl PendingGuard {
    fn is_active(&self) -> bool {
        PENDING.with_borrow(|p| p.is_active(&self.key, self.gen_id))
    }

    fn was_cancelled(&self) -> bool {
        PENDING.with_borrow(|p| p.was_cancelled(&self.key, self.gen_id))
    }
}

impl Drop for PendingGuard {
    fn drop(&mut self) {
        PENDING.with_borrow_mut(|p| p.finish(&self.key, self.gen_id));
    }
}

// Strictly stateless JS helpers (no module state, timers, or clocks) replacing fine-grained
// `js_sys::Reflect` / `Object` / `Function` calls across the Wasm boundary.
#[wasm_bindgen(inline_js = r#"
function isObj(v) {
  return v !== null && typeof v === 'object';
}
function swContainer() {
  const nav = globalThis.navigator;
  if (!isObj(nav)) return null;
  const sw = nav.serviceWorker;
  return isObj(sw) ? sw : null;
}
function notificationCtor() {
  if (!isObj(globalThis.window) || globalThis.isSecureContext !== true) return null;
  const ctor = globalThis.Notification;
  return typeof ctor === 'function' ? ctor : null;
}
export function swIsGranted() {
  try {
    const ctor = notificationCtor();
    return ctor !== null && ctor.permission === 'granted';
  } catch {
    return false;
  }
}
export function swGetRegistration() {
  try {
    const sw = swContainer();
    if (sw === null) return null;
    const fn = sw.getRegistration;
    if (typeof fn !== 'function') return null;
    const res = fn.call(sw);
    return res instanceof Promise ? res : null;
  } catch {
    return null;
  }
}
export function swClientUrl(maxLen) {
  try {
    const win = globalThis.window;
    if (!isObj(win)) return null;
    const loc = win.location;
    if (!isObj(loc)) return null;
    const origin = loc.origin;
    const pathname = loc.pathname;
    if (typeof origin !== 'string' || typeof pathname !== 'string') return null;
    const url = origin + pathname;
    return url.length <= maxLen ? url : null;
  } catch {
    return null;
  }
}
export function swShowNotification(reg, title, id, body, dataJson) {
  try {
    if (!isObj(reg)) return null;
    const fn = reg.showNotification;
    if (typeof fn !== 'function') return null;
    const [server, session, clientUrl, info] = JSON.parse(dataJson);
    const data = { id };
    if (server) data.server = server;
    if (session) data.session = session;
    if (clientUrl) data.clientUrl = clientUrl;
    data.info = info;
    const opts = {};
    if (body) opts.body = body;
    if (id) opts.tag = id;
    opts.silent = true;
    opts.data = data;
    const res = fn.call(reg, title, opts);
    return res instanceof Promise ? res : null;
  } catch {
    return null;
  }
}
export function swReadClickMessage(event, maxEntries, maxFieldLen) {
  try {
    const data = event.data;
    if (!isObj(data) || data.type !== 'NOTIFICATION_CLICK') return null;
    let id = '';
    try {
      const rawId = data.id;
      if (typeof rawId === 'string' && rawId.length <= maxFieldLen) id = rawId;
    } catch {}
    const out = [id];
    try {
      const arr = data.info;
      if (Array.isArray(arr)) {
        const count = arr.length < maxEntries ? arr.length : maxEntries;
        for (let i = 0; i < count; i++) {
          const pair = arr[i];
          if (!Array.isArray(pair) || pair.length < 2) continue;
          const k = pair[0];
          const v = pair[1];
          if (
            typeof k === 'string' &&
            k.length <= maxFieldLen &&
            typeof v === 'string' &&
            v.length <= maxFieldLen
          ) {
            out.push(k, v);
          }
        }
      }
    } catch {}
    return out;
  } catch {
    return null;
  }
}
export function swAddMessageListener(cb) {
  try {
    const sw = swContainer();
    if (sw === null) return false;
    const fn = sw.addEventListener;
    if (typeof fn !== 'function') return false;
    fn.call(sw, 'message', cb);
    return true;
  } catch {
    return false;
  }
}
"#)]
extern "C" {
    #[wasm_bindgen(js_name = swIsGranted)]
    fn js_is_granted() -> bool;
    #[wasm_bindgen(js_name = swGetRegistration)]
    fn js_get_registration() -> JsValue;
    #[wasm_bindgen(js_name = swClientUrl)]
    fn js_client_url(max_len: u32) -> Option<String>;
    #[wasm_bindgen(js_name = swShowNotification)]
    fn js_show_notification(
        reg: &JsValue,
        title: &str,
        id: &str,
        body: &str,
        data_json: &str,
    ) -> JsValue;
    #[wasm_bindgen(js_name = swReadClickMessage)]
    fn js_read_click_message(event: &JsValue, max_entries: u32, max_field_len: u32) -> JsValue;
    #[wasm_bindgen(js_name = swAddMessageListener)]
    fn js_add_message_listener(cb: &JsValue) -> bool;
}

#[cfg(rune_wasm_split)]
#[wasm_bindgen(inline_js = r#"
function isObj(v) {
  return v !== null && typeof v === 'object';
}
export function swRequestPermissionIfDefault() {
  try {
    if (!isObj(globalThis.window) || globalThis.isSecureContext !== true) return null;
    const ctor = globalThis.Notification;
    if (typeof ctor !== 'function' || ctor.permission !== 'default') return null;
    const fn = ctor.requestPermission;
    if (typeof fn !== 'function') return null;
    const res = fn.call(ctor);
    return res instanceof Promise ? res : null;
  } catch {
    return null;
  }
}
export function swGetNotificationsByTag(reg, tag) {
  try {
    if (!isObj(reg)) return null;
    const fn = reg.getNotifications;
    if (typeof fn !== 'function') return null;
    const res = fn.call(reg, { tag });
    return res instanceof Promise ? res : null;
  } catch {
    return null;
  }
}
export function swCloseNotificationList(list) {
  try {
    if (!Array.isArray(list)) return;
    const len = list.length;
    for (let i = 0; i < len; i++) {
      try {
        const note = list[i];
        if (!isObj(note)) continue;
        const fn = note.close;
        if (typeof fn === 'function') fn.call(note);
      } catch {}
    }
  } catch {}
}
"#)]
extern "C" {
    #[wasm_bindgen(js_name = swRequestPermissionIfDefault)]
    fn js_request_permission_if_default() -> JsValue;
    #[wasm_bindgen(js_name = swGetNotificationsByTag)]
    fn js_get_notifications_by_tag(reg: &JsValue, tag: &str) -> JsValue;
    #[wasm_bindgen(js_name = swCloseNotificationList)]
    fn js_close_notification_list(list: &JsValue);
}

pub(super) fn is_granted() -> bool {
    js_is_granted()
}

#[cfg(rune_wasm_split)]
pub(super) fn request_permission_if_default() {
    if let Ok(promise) = js_request_permission_if_default().dyn_into::<Promise>() {
        drop(spawn_async("web-sw-permission", async move {
            let _outcome = JsFuture::from(promise).await;
        }));
    }
}

#[cfg_attr(target_arch = "wasm32", inline(never))]
fn registration_promise() -> Option<Promise> {
    js_get_registration().dyn_into::<Promise>().ok()
}

#[cfg(rune_wasm_split)]
#[cfg_attr(target_arch = "wasm32", inline(never))]
fn notifications_by_tag_promise(reg: &JsValue, tag: &str) -> Option<Promise> {
    js_get_notifications_by_tag(reg, tag).dyn_into::<Promise>().ok()
}

#[cfg(rune_wasm_split)]
#[cfg_attr(target_arch = "wasm32", inline(never))]
fn close_notification_list(list_val: &JsValue) {
    js_close_notification_list(list_val);
}

/// Closes delivered Service Worker notifications matching `tag` without referencing `rune_notify`
/// while the `notifications` split chunk is unloaded.
#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
pub(super) fn close_tag(tag: &str) {
    if tag.is_empty() || !is_granted() {
        return;
    }
    let Some(reg_promise) = registration_promise() else {
        return;
    };
    let tag = tag.to_owned();
    drop(spawn_async("web-sw-close-tag", async move {
        let Ok(reg) = JsFuture::from(reg_promise).await else {
            return;
        };
        let list_promise = notifications_by_tag_promise(&reg, &tag);
        drop((reg, tag));
        let Some(list_promise) = list_promise else {
            return;
        };
        if let Ok(list_val) = JsFuture::from(list_promise).await {
            close_notification_list(&list_val);
        }
    }));
}

fn normalize_http_base(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.chars().any(char::is_whitespace) {
        return None;
    }
    let after_scheme = trimmed
        .strip_prefix("https://")
        .or_else(|| trimmed.strip_prefix("http://"))
        .or_else(|| {
            let lower = trimmed.get(..8)?.to_ascii_lowercase();
            lower.starts_with("https://").then(|| &trimmed[8..])
        })
        .or_else(|| {
            let lower = trimmed.get(..7)?.to_ascii_lowercase();
            lower.starts_with("http://").then(|| &trimmed[7..])
        })?;
    if after_scheme.is_empty()
        || after_scheme.starts_with('/')
        || after_scheme.contains(['?', '#', '@'])
    {
        return None;
    }
    let stripped = trimmed.trim_end_matches('/');
    (stripped.len() <= MAX_FIELD_LEN).then(|| stripped.to_owned())
}

fn resolve_server_url(raw: Option<&str>) -> String {
    let candidate = match raw.map(str::trim) {
        Some(s) if !s.is_empty() && s != opencode_kit::servers::ServerKey::SIDECAR => {
            normalize_http_base(s)
        }
        _ => crate::servers::runtime::own_server()
            .map(|s| s.base)
            .or_else(|| crate::arg("--server"))
            .as_deref()
            .and_then(normalize_http_base),
    };
    candidate.unwrap_or_default()
}

fn sanitized_client_url() -> String {
    // Re-check UTF-8 byte length after JS's UTF-16 code-unit pre-filter (`utf8_len >= utf16_len`).
    js_client_url(MAX_FIELD_LEN as u32)
        .filter(|url| url.len() <= MAX_FIELD_LEN)
        .unwrap_or_default()
}

struct ShowPayload {
    title: String,
    body: String,
    server: String,
    session: String,
    client_url: String,
    pairs: Vec<(String, String)>,
}

#[cfg_attr(target_arch = "wasm32", inline(never))]
fn build_show_payload(title: &str, body: &str, info: &[(&str, &str)]) -> ShowPayload {
    ShowPayload {
        title: title.to_owned(),
        body: body.to_owned(),
        server: resolve_server_url(info.iter().find(|&&(k, _)| k == "server").map(|&(_, v)| v)),
        session: info
            .iter()
            .find(|&&(k, _)| k == "session")
            .map(|&(_, v)| v)
            .filter(|s| s.len() <= MAX_FIELD_LEN)
            .unwrap_or("")
            .to_owned(),
        client_url: sanitized_client_url(),
        pairs: info
            .iter()
            .take(MAX_INFO_ENTRIES)
            .map(|&(k, v)| (k.to_owned(), v.to_owned()))
            .collect(),
    }
}

#[cfg_attr(target_arch = "wasm32", inline(never))]
fn invoke_show_notification(
    reg: &JsValue,
    guard: &PendingGuard,
    id: &str,
    payload: ShowPayload,
) -> Option<Promise> {
    if !guard.is_active() || !is_granted() || rune_notify::app_focused() {
        return None;
    }
    let data_json = serde_json::to_string(&(
        &payload.server,
        &payload.session,
        &payload.client_url,
        &payload.pairs,
    ))
    .ok()?;
    js_show_notification(reg, &payload.title, id, &payload.body, &data_json)
        .dyn_into::<Promise>()
        .ok()
}

fn post(id: &str, title: &str, body: &str, info: &[(&str, &str)]) -> bool {
    if !is_granted() || rune_notify::app_focused() {
        return false;
    }
    let Some(reg_promise) = registration_promise() else {
        return false;
    };
    let (key, gen_id) = PENDING.with_borrow_mut(|p| p.start(id));
    let guard = PendingGuard { key, gen_id };
    let id = id.to_owned();
    let payload = build_show_payload(title, body, info);
    drop(spawn_async("web-sw-post", async move {
        let Ok(reg) = JsFuture::from(reg_promise).await else {
            return;
        };
        let show_promise = invoke_show_notification(&reg, &guard, &id, payload);
        drop(reg);
        if let Some(promise) = show_promise {
            drop(JsFuture::from(promise).await);
            if guard.was_cancelled() && !id.is_empty() {
                rune_notify::remove_group(&id);
            }
        }
    }));
    true
}

fn remove(id: &str) {
    if id.is_empty() {
        return;
    }
    PENDING.with_borrow_mut(|p| p.cancel(id));
    rune_notify::remove_group(id);
}

fn handle_sw_message(event: &JsValue) {
    let Ok(out) = js_read_click_message(event, MAX_INFO_ENTRIES as u32, MAX_FIELD_LEN as u32)
        .dyn_into::<Array>()
    else {
        return;
    };
    let len = out.length();
    if len == 0 {
        return;
    }
    let id = out
        .get(0)
        .as_string()
        .filter(|s| s.len() <= MAX_FIELD_LEN)
        .unwrap_or_default();
    let mut info = Vec::with_capacity((((len - 1) / 2) as usize).min(MAX_INFO_ENTRIES));
    let last_key = len - 1;
    let mut i = 1;
    while i < last_key {
        if let Some(k) = out.get(i).as_string().filter(|s| s.len() <= MAX_FIELD_LEN)
            && let Some(v) = out.get(i + 1).as_string().filter(|s| s.len() <= MAX_FIELD_LEN)
        {
            info.push((k, v));
        }
        i += 2;
    }
    #[cfg(not(rune_wasm_split))]
    opencode_feature_notifications::clicked(&rune_notify::Click { id, info });
    #[cfg(rune_wasm_split)]
    if let Some(handler) = CLICK_HANDLER.get() {
        handler(id, info);
    } else {
        super::split::enqueue_sw_click(id, info);
    }
}

pub(super) fn install_fallback() {
    opencode_feature_notifications::set_web_fallback(post, remove);
}

pub(super) fn install_listener() {
    static INSTALLED: Once = Once::new();
    INSTALLED.call_once(|| {
        let cb = Closure::<dyn FnMut(JsValue)>::new(|event: JsValue| handle_sw_message(&event));
        if js_add_message_listener(cb.as_ref()) {
            cb.forget();
        }
    });
}

#[cfg(not(rune_wasm_split))]
pub(super) fn install() {
    install_fallback();
    install_listener();
}
