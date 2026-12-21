//! Browser Service Worker fallback (`ServiceWorkerRegistration.showNotification`) for platforms
//! where page-level `new Notification(...)` throws `TypeError` (such as Android Chrome and iOS
//! PWAs), plus a listener forwarding `NOTIFICATION_CLICK` messages from `sw.js` into
//! `opencode-feature-notifications`.

#[cfg(rune_wasm_split)]
use std::cell::Cell;
use std::cell::RefCell;
use std::collections::HashMap;
use std::sync::Once;

use js_sys::{Array, Function, Object, Promise, Reflect};
use opencode_kit::async_task::spawn_async;
use wasm_bindgen::closure::Closure;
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

fn is_non_null_object(value: &JsValue) -> bool {
    !value.is_null() && !value.is_undefined() && value.is_object()
}

fn service_worker_container() -> Option<JsValue> {
    let global = js_sys::global();
    let nav = Reflect::get(&global, &JsValue::from_str("navigator")).ok()?;
    if !is_non_null_object(&nav) {
        return None;
    }
    let sw = Reflect::get(&nav, &JsValue::from_str("serviceWorker")).ok()?;
    is_non_null_object(&sw).then_some(sw)
}

fn notification_ctor() -> Option<Function> {
    let global = js_sys::global();
    let win = Reflect::get(&global, &JsValue::from_str("window")).ok()?;
    if !is_non_null_object(&win) {
        return None;
    }
    let secure = Reflect::get(&global, &JsValue::from_str("isSecureContext"))
        .ok()
        .and_then(|v| v.as_bool())
        == Some(true);
    if !secure {
        return None;
    }
    Reflect::get(&global, &JsValue::from_str("Notification"))
        .ok()
        .and_then(|v| v.dyn_into::<Function>().ok())
}

pub(super) fn is_granted() -> bool {
    let Some(ctor) = notification_ctor() else {
        return false;
    };
    Reflect::get(ctor.as_ref(), &JsValue::from_str("permission"))
        .ok()
        .and_then(|v| v.as_string())
        .as_deref()
        == Some("granted")
}

#[cfg(rune_wasm_split)]
pub(super) fn request_permission_if_default() {
    let Some(ctor) = notification_ctor() else {
        return;
    };
    let is_default = Reflect::get(ctor.as_ref(), &JsValue::from_str("permission"))
        .ok()
        .and_then(|v| v.as_string())
        .as_deref()
        == Some("default");
    if !is_default {
        return;
    }
    let Ok(req_fn) = Reflect::get(ctor.as_ref(), &JsValue::from_str("requestPermission"))
        .and_then(JsCast::dyn_into::<Function>)
    else {
        return;
    };
    if let Ok(result) = req_fn.call0(ctor.as_ref())
        && let Ok(promise) = result.dyn_into::<Promise>()
    {
        drop(spawn_async("web-sw-permission", async move {
            let _outcome = JsFuture::from(promise).await;
        }));
    }
}

#[cfg_attr(target_arch = "wasm32", inline(never))]
fn registration_promise() -> Option<Promise> {
    let sw = service_worker_container()?;
    let get_reg = Reflect::get(&sw, &JsValue::from_str("getRegistration"))
        .and_then(JsCast::dyn_into::<Function>)
        .ok()?;
    get_reg.call0(&sw).and_then(JsCast::dyn_into::<Promise>).ok()
}

#[cfg(rune_wasm_split)]
#[cfg_attr(target_arch = "wasm32", inline(never))]
fn notifications_by_tag_promise(reg: &JsValue, tag: &str) -> Option<Promise> {
    if !is_non_null_object(reg) {
        return None;
    }
    let get_notes = Reflect::get(reg, &JsValue::from_str("getNotifications"))
        .and_then(JsCast::dyn_into::<Function>)
        .ok()?;
    let filter = Object::new();
    if Reflect::set(&filter, &JsValue::from_str("tag"), &JsValue::from_str(tag)).ok() != Some(true)
    {
        return None;
    }
    get_notes.call1(reg, &filter).and_then(JsCast::dyn_into::<Promise>).ok()
}

#[cfg(rune_wasm_split)]
#[cfg_attr(target_arch = "wasm32", inline(never))]
fn close_notification_list(list_val: JsValue) {
    let Ok(list) = list_val.dyn_into::<Array>() else {
        return;
    };
    let close_key = JsValue::from_str("close");
    for i in 0..list.length() {
        let note = list.get(i);
        if is_non_null_object(&note)
            && let Ok(close_fn) =
                Reflect::get(&note, &close_key).and_then(JsCast::dyn_into::<Function>)
        {
            let _closed = close_fn.call0(&note);
        }
    }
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
            close_notification_list(list_val);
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
    let Some(win) = Reflect::get(&js_sys::global(), &JsValue::from_str("window"))
        .ok()
        .filter(is_non_null_object)
    else {
        return String::new();
    };
    let Some(loc) = Reflect::get(&win, &JsValue::from_str("location"))
        .ok()
        .filter(is_non_null_object)
    else {
        return String::new();
    };
    let (Some(origin), Some(pathname)) = (
        Reflect::get(&loc, &JsValue::from_str("origin"))
            .ok()
            .and_then(|v| v.as_string()),
        Reflect::get(&loc, &JsValue::from_str("pathname"))
            .ok()
            .and_then(|v| v.as_string()),
    ) else {
        return String::new();
    };
    let url = format!("{origin}{pathname}");
    if url.len() <= MAX_FIELD_LEN {
        url
    } else {
        String::new()
    }
}

fn build_show_options(
    id: &str,
    body: &str,
    server: &str,
    session: &str,
    client_url: &str,
    pairs: &[(String, String)],
) -> Object {
    let opts = Object::new();
    if !body.is_empty() {
        let _ = Reflect::set(&opts, &JsValue::from_str("body"), &JsValue::from_str(body));
    }
    if !id.is_empty() {
        let _ = Reflect::set(&opts, &JsValue::from_str("tag"), &JsValue::from_str(id));
    }
    let _ = Reflect::set(
        &opts,
        &JsValue::from_str("silent"),
        &JsValue::from_bool(true),
    );
    let info_arr = Array::new();
    for (k, v) in pairs {
        info_arr.push(&Array::of2(&JsValue::from_str(k), &JsValue::from_str(v)));
    }
    let data = Object::new();
    let _ = Reflect::set(&data, &JsValue::from_str("id"), &JsValue::from_str(id));
    if !server.is_empty() {
        let _ = Reflect::set(
            &data,
            &JsValue::from_str("server"),
            &JsValue::from_str(server),
        );
    }
    if !session.is_empty() {
        let _ = Reflect::set(
            &data,
            &JsValue::from_str("session"),
            &JsValue::from_str(session),
        );
    }
    if !client_url.is_empty() {
        let _ = Reflect::set(
            &data,
            &JsValue::from_str("clientUrl"),
            &JsValue::from_str(client_url),
        );
    }
    let _ = Reflect::set(&data, &JsValue::from_str("info"), &info_arr);
    let _ = Reflect::set(&opts, &JsValue::from_str("data"), &data);
    opts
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
    if !is_non_null_object(reg) {
        return None;
    }
    let show = Reflect::get(reg, &JsValue::from_str("showNotification"))
        .and_then(JsCast::dyn_into::<Function>)
        .ok()?;
    let opts = build_show_options(
        id,
        &payload.body,
        &payload.server,
        &payload.session,
        &payload.client_url,
        &payload.pairs,
    );
    show.call2(reg, &JsValue::from_str(&payload.title), &opts)
        .and_then(JsCast::dyn_into::<Promise>)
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
    let Ok(data) = Reflect::get(event, &JsValue::from_str("data")) else {
        return;
    };
    if !is_non_null_object(&data) {
        return;
    }
    let is_click = Reflect::get(&data, &JsValue::from_str("type"))
        .ok()
        .and_then(|v| v.as_string())
        .as_deref()
        == Some("NOTIFICATION_CLICK");
    if !is_click {
        return;
    }
    let id = Reflect::get(&data, &JsValue::from_str("id"))
        .ok()
        .and_then(|v| v.as_string())
        .filter(|s| s.len() <= MAX_FIELD_LEN)
        .unwrap_or_default();
    let mut info = Vec::new();
    if let Ok(arr) =
        Reflect::get(&data, &JsValue::from_str("info")).and_then(JsCast::dyn_into::<Array>)
    {
        let count = (arr.length() as usize).min(MAX_INFO_ENTRIES);
        for i in 0..count {
            if let Ok(pair) = arr.get(i as u32).dyn_into::<Array>()
                && pair.length() >= 2
                && let Some(k) = pair.get(0).as_string().filter(|s| s.len() <= MAX_FIELD_LEN)
                && let Some(v) = pair.get(1).as_string().filter(|s| s.len() <= MAX_FIELD_LEN)
            {
                info.push((k, v));
            }
        }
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
        let Some(sw) = service_worker_container() else {
            return;
        };
        let Ok(add) = Reflect::get(&sw, &JsValue::from_str("addEventListener"))
            .and_then(JsCast::dyn_into::<Function>)
        else {
            return;
        };
        let cb = Closure::<dyn FnMut(JsValue)>::new(|event: JsValue| handle_sw_message(&event));
        if add
            .call2(&sw, &JsValue::from_str("message"), cb.as_ref())
            .is_ok()
        {
            cb.forget();
        }
    });
}

#[cfg(not(rune_wasm_split))]
pub(super) fn install() {
    install_fallback();
    install_listener();
}
