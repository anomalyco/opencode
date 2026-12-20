//! What each window keeps across launches, in the rows Desktop keeps it in
//! (`packages/desktop/src/main/windows`, `storage/state.ts`): the open windows' ids (`windowIds`
//! in `opencode.settings`), each window's tabs, page, closed tabs and panes (one row per key of
//! `opencode.window.<id>.dat`), each draft its own document, and the window's frame
//! (`window_state`). All of it lives in the app's database (`super::host::WindowsStorage`).

#![forbid(unsafe_code)]

use opencode_kit::json::lenient::StrictIgnored;
use serde_json::Value;

use super::host;

#[cfg(not(target_arch = "wasm32"))]
pub use opencode_storage::WindowFrame as Frame;

/// The window ids saved at the last quit, in the order they opened; none when no list was
/// ever saved (a fresh profile).
pub fn saved_ids() -> Option<Vec<String>> {
    host::storage_window_ids()
}

pub fn save_ids(ids: &[String]) {
    host::storage_save_window_ids(ids);
}

/// A new window's id (Desktop's `randomUUID`).
pub fn new_id() -> String {
    let id = opencode_kit::client::session_id();
    id.strip_prefix("ses_").unwrap_or(&id).to_owned()
}

/// Maximum number of inactive per-tab browser window namespaces retained per server before pruning.
#[cfg(target_arch = "wasm32")]
const MAX_WEB_TAB_WINDOWS: usize = 8;
/// Grace window before an inactive sub-tab namespace is eligible for cleanup.
#[cfg(target_arch = "wasm32")]
const STALE_TAB_GRACE_MS: i64 = 60_000;
#[cfg(target_arch = "wasm32")]
use tab_liveness::{claim_live_tab, install_live_tab_lifecycle, js_storage_get, js_storage_set, read_live_tabs};

/// Event-driven browser tab liveness backed by exclusive Web Locks (`navigator.locks`), releasing
/// automatically on crash or unload and falling back to a 5 s `setInterval` heartbeat when unavailable.
#[cfg(target_arch = "wasm32")]
mod tab_liveness {
    use std::{cell::RefCell, rc::Rc};
    use js_sys::{Array, Date, Function, Object, Promise, Reflect};
    use serde_json::{Map, Value};
    use wasm_bindgen::{JsCast, JsValue, closure::Closure};
    use web_sys::EventTarget;

    const LIVE_TAB_TTL_MS: i64 = 15_000;
    const LIVE_TAB_HEARTBEAT_MS: i32 = 5_000;
    const LIVE_TAB_LOCK_PREFIX: &str = "opencode:tab:";

    struct TabLockState { active: bool, epoch: u32, abort: Option<JsValue>, release: Option<Function>, interval: Option<i32>, hb: Option<Closure<dyn FnMut()>> }
    struct TabLiveness { live_key: String, window_id: String, instance_id: String, noop: JsValue, inner: RefCell<TabLockState> }

    fn now_ms() -> i64 { Date::now() as i64 }
    fn get_fn(obj: &JsValue, name: &str) -> Option<Function> { Reflect::get(obj, &name.into()).ok()?.dyn_into().ok() }
    fn listen(target: &EventTarget, event: &str, cb: JsValue) { drop(target.add_event_listener_with_callback(event, cb.unchecked_ref())); }
    fn is_locked_tab(entry: &Value) -> bool { entry.get("lock").and_then(Value::as_bool) == Some(true) }
    fn tab_owner(entry: &Value) -> Option<&str> { entry.get("owner").and_then(Value::as_str) }
    fn claim_self(tab: &TabLiveness, locked: bool) { claim_live_tab(&tab.live_key, &tab.window_id, &tab.instance_id, now_ms(), locked); }
    fn write_live_tabs(live_key: &str, map: &Map<String, Value>) { if let Ok(s) = serde_json::to_string(map) { js_storage_set("localStorage", live_key, &s); } }
    fn stop_heartbeat(id: Option<i32>, hb: Option<Closure<dyn FnMut()>>) { if let Some(id) = id && let Some(w) = web_sys::window() { w.clear_interval_with_handle(id); } drop(hb); }
    fn call_method(this: &JsValue, f: &Function, args: &[&JsValue]) -> Result<JsValue, JsValue> {
        let list = Array::new();
        for &a in args { list.push(a); }
        Reflect::apply(f, this, &list)
    }
    fn js_storage(prop: &str) -> Option<JsValue> { Reflect::get(&web_sys::window()?, &prop.into()).ok().filter(|s| !s.is_null() && !s.is_undefined()) }
    pub(super) fn js_storage_get(prop: &str, key: &str) -> Option<String> { let s = js_storage(prop)?; get_fn(&s, "getItem")?.call1(&s, &key.into()).ok()?.as_string() }
    pub(super) fn js_storage_set(prop: &str, key: &str, value: &str) { if let Some(s) = js_storage(prop) && let Some(f) = get_fn(&s, "setItem") { drop(f.call2(&s, &key.into(), &value.into())); } }
    fn web_locks() -> Option<(JsValue, Function, Function)> {
        let nav = Reflect::get(&web_sys::window()?, &"navigator".into()).ok().filter(JsValue::is_object)?;
        let mgr = Reflect::get(&nav, &"locks".into()).ok().filter(|v| v.is_object() && !v.is_null())?;
        let (req, query) = (get_fn(&mgr, "request")?, get_fn(&mgr, "query")?);
        Some((mgr, req, query))
    }
    pub(super) fn read_live_tabs(live_key: &str, now: i64) -> Map<String, Value> {
        let trust_locks = web_locks().is_some();
        let mut map = js_storage_get("localStorage", live_key).and_then(|raw| serde_json::from_str::<Map<String, Value>>(&raw).ok()).unwrap_or_default();
        map.retain(|_, v| (trust_locks && is_locked_tab(v)) || now.saturating_sub(v.get("seen").and_then(Value::as_i64).unwrap_or(0)) <= LIVE_TAB_TTL_MS);
        map
    }
    pub(super) fn claim_live_tab(live_key: &str, window_id: &str, instance_id: &str, now: i64, locked: bool) {
        let mut map = read_live_tabs(live_key, now);
        let entry = if locked { serde_json::json!({ "owner": instance_id, "seen": now, "lock": true }) } else { serde_json::json!({ "owner": instance_id, "seen": now }) };
        map.insert(window_id.to_owned(), entry);
        write_live_tabs(live_key, &map);
    }
    fn release_live_tab(tab: &TabLiveness) {
        let mut map = read_live_tabs(&tab.live_key, now_ms());
        if map.get(&tab.window_id).and_then(tab_owner) == Some(tab.instance_id.as_str()) { map.remove(&tab.window_id); write_live_tabs(&tab.live_key, &map); }
    }
    fn start_fallback(tab: &Rc<TabLiveness>) {
        let Some(win) = web_sys::window() else { return };
        let skip = { let s = tab.inner.borrow(); !s.active || s.release.is_some() || s.interval.is_some() };
        if skip { return; }
        let ht = Rc::clone(tab);
        let hb = Closure::<dyn FnMut()>::new(move || claim_self(&ht, false));
        let Ok(id) = win.set_interval_with_callback_and_timeout_and_arguments_0(hb.as_ref().unchecked_ref(), LIVE_TAB_HEARTBEAT_MS) else { return };
        let mut s = tab.inner.borrow_mut();
        if !s.active || s.release.is_some() || s.interval.is_some() { drop(s); stop_heartbeat(Some(id), Some(hb)); return; }
        (s.interval, s.hb) = (Some(id), Some(hb));
    }
    fn abort_controller() -> Option<(JsValue, JsValue)> {
        let ctrl = Reflect::construct(&get_fn(&web_sys::window()?, "AbortController")?, &Array::new()).ok()?;
        Reflect::get(&ctrl, &"signal".into()).ok().filter(|s| !s.is_null() && !s.is_undefined()).map(|sig| (ctrl, sig))
    }

    fn begin_tracking(tab: &Rc<TabLiveness>) {
        let Some((mgr, req, _)) = web_locks() else { start_fallback(tab); return };
        let abort_pair = abort_controller();
        let epoch = {
            let mut s = tab.inner.borrow_mut();
            if !s.active { return; }
            s.epoch = s.epoch.wrapping_add(1);
            s.abort = abort_pair.as_ref().map(|(ctrl, _)| ctrl.clone());
            s.epoch
        };
        let gt = Rc::clone(tab);
        let on_grant = Closure::once_into_js(move |_: JsValue| -> JsValue {
            let stale = { let s = gt.inner.borrow(); !s.active || s.epoch != epoch };
            if stale { return JsValue::UNDEFINED; }
            let mut resolve_fn = None;
            let promise = Promise::new(&mut |resolve, _| resolve_fn = Some(resolve));
            let Some(resolve) = resolve_fn else { return JsValue::UNDEFINED };
            let (old_id, old_hb) = {
                let mut s = gt.inner.borrow_mut();
                if !s.active || s.epoch != epoch { return JsValue::UNDEFINED; }
                (s.abort, s.release) = (None, Some(resolve));
                (s.interval.take(), s.hb.take())
            };
            stop_heartbeat(old_id, old_hb);
            claim_self(&gt, true);
            JsValue::from(promise)
        });
        let name = JsValue::from_str(&format!("{LIVE_TAB_LOCK_PREFIX}{}", tab.window_id));
        let promise = match abort_pair {
            Some((_, sig)) => { let opts = Object::new(); drop(Reflect::set(&opts, &"signal".into(), &sig)); call_method(&mgr, &req, &[&name, &JsValue::from(opts), &on_grant]) }
            None => call_method(&mgr, &req, &[&name, &on_grant]),
        };
        if let Ok(p) = promise && let Some(catch_fn) = get_fn(&p, "catch") {
            let rt = Rc::clone(tab);
            let on_reject = Closure::once_into_js(move |_: JsValue| {
                { let mut s = rt.inner.borrow_mut(); if !s.active || s.epoch != epoch { return; } (s.abort, s.release) = (None, None); }
                claim_self(&rt, false);
                start_fallback(&rt);
            });
            if call_method(&p, &catch_fn, &[&on_reject]).is_ok() { return; }
        }
        let mut s = tab.inner.borrow_mut();
        if s.epoch == epoch { s.abort = None; }
        let fallback = s.active && s.epoch == epoch && s.release.is_none();
        drop(s);
        if fallback { start_fallback(tab); }
    }

    fn reconcile_locked_tabs(tab: &TabLiveness) {
        let Some((mgr, _, query)) = web_locks() else { return };
        // Snapshot `(id, owner)` before `query()` so a tab acquired while `query()` is in flight is never pruned.
        let candidates: Vec<(String, Option<String>)> = read_live_tabs(&tab.live_key, now_ms())
            .into_iter()
            .filter(|(id, v)| id != &tab.window_id && is_locked_tab(v))
            .map(|(id, v)| (id, tab_owner(&v).map(str::to_owned)))
            .collect();
        if candidates.is_empty() { return; }
        let Ok(promise) = Reflect::apply(&query, &mgr, &Array::new()) else { return };
        let Some(then_fn) = get_fn(&promise, "then") else { return };
        let live_key = tab.live_key.clone();
        let on_ok = Closure::once_into_js(move |snapshot: JsValue| {
            let Ok(held) = Reflect::get(&snapshot, &"held".into()).and_then(JsCast::dyn_into::<Array>) else { return };
            let held_ids: Vec<String> = (0..held.length()).filter_map(|i| {
                let s = Reflect::get(&held.get(i), &"name".into()).ok()?.as_string()?;
                s.strip_prefix(LIVE_TAB_LOCK_PREFIX).map(str::to_owned)
            }).collect();
            let mut map = read_live_tabs(&live_key, now_ms());
            let before = map.len();
            map.retain(|id, v| !is_locked_tab(v) || held_ids.iter().any(|h| h == id) || !candidates.iter().any(|(cid, co)| cid == id && co.as_deref() == tab_owner(v)));
            if map.len() != before { write_live_tabs(&live_key, &map); }
        });
        drop(call_method(&promise, &then_fn, &[&on_ok, &tab.noop]));
    }

    pub(super) fn install_live_tab_lifecycle(live_key: String, window_id: String, instance_id: String) {
        let Some(win) = web_sys::window() else { return };
        let tab = Rc::new(TabLiveness {
            live_key, window_id, instance_id,
            noop: Closure::<dyn FnMut(JsValue)>::new(|_| {}).into_js_value(),
            inner: RefCell::new(TabLockState { active: true, epoch: 0, abort: None, release: None, interval: None, hb: None }),
        });
        begin_tracking(&tab);
        reconcile_locked_tabs(&tab);
        let ht = Rc::clone(&tab);
        listen(&win, "pagehide", Closure::<dyn FnMut()>::new(move || {
            let (abort, release, id, hb) = { let mut s = ht.inner.borrow_mut(); (s.active, s.epoch) = (false, s.epoch.wrapping_add(1)); (s.abort.take(), s.release.take(), s.interval.take(), s.hb.take()) };
            stop_heartbeat(id, hb);
            release_live_tab(&ht);
            if let Some(ctrl) = abort && let Some(f) = get_fn(&ctrl, "abort") { drop(f.call0(&ctrl)); }
            if let Some(rel) = release { drop(rel.call0(&JsValue::UNDEFINED)); }
        }).into_js_value());
        let st = Rc::clone(&tab);
        listen(&win, "pageshow", Closure::<dyn FnMut()>::new(move || {
            { let mut s = st.inner.borrow_mut(); if s.active { return; } s.active = true; }
            claim_self(&st, false);
            begin_tracking(&st);
            reconcile_locked_tabs(&st);
        }).into_js_value());
        let et = Rc::clone(&tab);
        listen(&win, "storage", Closure::<dyn FnMut(JsValue)>::new(move |ev: JsValue| {
            if !Reflect::get(&ev, &"key".into()).is_ok_and(|k| k.is_null() || k.as_string().as_deref() == Some(et.live_key.as_str())) { return; }
            let (active, locked) = { let s = et.inner.borrow(); (s.active, s.release.is_some()) };
            if !active { return; }
            if locked && read_live_tabs(&et.live_key, now_ms()).get(&et.window_id).is_none_or(|v| !is_locked_tab(v) || tab_owner(v) != Some(et.instance_id.as_str())) { claim_self(&et, true); }
            reconcile_locked_tabs(&et);
        }).into_js_value());
        if let Ok(doc) = Reflect::get(&win, &"document".into()).and_then(JsCast::dyn_into::<EventTarget>) {
            let vd = doc.clone();
            listen(&doc, "visibilitychange", Closure::<dyn FnMut()>::new(move || {
                if Reflect::get(&vd, &"visibilityState".into()).ok().and_then(|v| v.as_string()).as_deref() == Some("visible") && tab.inner.borrow().active { reconcile_locked_tabs(&tab); }
            }).into_js_value());
        }
    }
}

#[cfg(target_arch = "wasm32")]
fn copy_window_rows(dst_id: &str, rows: std::collections::BTreeMap<String, std::sync::Arc<str>>) {
    if rows.is_empty() {
        return;
    }
    let dst_ns = opencode_storage::window_namespace(dst_id);
    for (k, v) in rows {
        host::storage_set(&dst_ns, &k, v.to_string());
    }
}

/// Returns this browser tab's isolated window ID:
/// - The primary tab (or legacy single-tab user / F5 reload) keeps the legacy `browser.<hash>` ID
///   when uncontested in the live-tab registry, preserving 100% of legacy tabs and IndexedDB drafts.
/// - Concurrent sibling tabs and duplicated tabs (where `sessionStorage` was copied from a live
///   tab!) automatically mint a fresh `browser.<hash>.<sub8>` ID seeded from the last active server
///   snapshot without clobbering any live sibling tab.
#[cfg(target_arch = "wasm32")]
pub(super) fn web_tab_window_id(canonical_server: &str) -> String {
    let hash = super::registry::fnv1a_64(canonical_server.as_bytes());
    let base_id = format!("browser.{hash:016x}");
    let ss_key = format!("opencode.tab_window_id.{hash:016x}");
    let live_key = format!("opencode.tabs.live.{hash:016x}");
    let last_key = format!("browserLastWindow.{hash:016x}");
    let hist_key = format!("browserWindowHistory.{hash:016x}");
    let now = js_sys::Date::now() as i64;
    let instance_id = new_id();
    let live = read_live_tabs(&live_key, now);
    let ss_existing = js_storage_get("sessionStorage", &ss_key).filter(|s| !s.is_empty());
    // Skip migrating into `base_id` (and omit the marker) while `base_id` is owned by another
    // live tab (including a duplicated tab carrying `base_id` in `sessionStorage`) so migration
    // runs once `base_id` is uncontested without clobbering live state.
    let migrated_legacy = if !live.contains_key(&base_id) {
        super::legacy_web::maybe_migrate_legacy_browser_window(&base_id, canonical_server, hash)
    } else {
        false
    };

    // 1. Reload of this exact tab (and not a Duplicate Tab whose window ID is still live elsewhere).
    if let Some(ref existing) = ss_existing
        && !live.contains_key(existing)
    {
        let mut target = existing.clone();
        if migrated_legacy && existing != &base_id {
            let existing_rows = host::storage_window_rows(existing);
            if !super::legacy_web::rows_have_tabs(&existing_rows) {
                if !live.contains_key(&base_id) && !super::legacy_web::rows_have_protected_data(&existing_rows) {
                    js_storage_set("sessionStorage", &ss_key, &base_id);
                    target = base_id;
                } else {
                    super::legacy_web::copy_missing_window_rows(
                        existing,
                        &existing_rows,
                        host::storage_window_rows(&base_id),
                    );
                }
            }
        }
        claim_live_tab(&live_key, &target, &instance_id, now, false);
        install_live_tab_lifecycle(live_key, target.clone(), instance_id);
        return target;
    }

    // 2. First/primary tab on this server when `browser.<hash>` is not live elsewhere: preserve the
    //    legacy `browser.<hash>` ID so existing users keep all legacy IndexedDB drafts seamlessly.
    if ss_existing.is_none() && !live.contains_key(&base_id) {
        js_storage_set("sessionStorage", &ss_key, &base_id);
        claim_live_tab(&live_key, &base_id, &instance_id, now, false);
        install_live_tab_lifecycle(live_key, base_id.clone(), instance_id);
        return base_id;
    }

    // 3. Concurrent sibling tab or Duplicate Tab: mint a fresh `browser.<hash>.<sub8>` sub-ID.
    let raw = new_id();
    let suffix = &raw[raw.len().saturating_sub(8)..];
    let tab_id = format!("{base_id}.{suffix}");
    js_storage_set("sessionStorage", &ss_key, &tab_id);
    claim_live_tab(&live_key, &tab_id, &instance_id, now, false);
    install_live_tab_lifecycle(live_key.clone(), tab_id.clone(), instance_id);

    // Seed initial tabs/layout from the duplicated tab (if Duplicate Tab) or last active server tab.
    let last_id = host::storage_text_fresh("opencode.settings", &last_key)
        .and_then(|s| serde_json::from_str::<String>(&s).ok().or(Some(s.to_string())))
        .filter(|s| !s.is_empty() && s != &tab_id);
    let source_id = ss_existing.as_deref().or(last_id.as_deref()).unwrap_or(&base_id);
    let mut seed_rows = host::storage_window_rows(source_id);
    if migrated_legacy && source_id != base_id.as_str() && !super::legacy_web::rows_have_tabs(&seed_rows) {
        seed_rows = host::storage_window_rows(&base_id);
    }
    copy_window_rows(&tab_id, seed_rows);
    host::storage_set_json("opencode.settings", &last_key, &Value::String(tab_id.clone()));

    // Maintain a bounded history of sub-tab IDs and prune ONLY stale inactive entries (never any
    // active live sibling tab, `base_id`, `tab_id`, or `last_id`), cleaning up both localStorage
    // rows and obsolete IndexedDB draft documents.
    let mut history: Vec<(String, i64)> = host::storage_text_fresh("opencode.settings", &hist_key)
        .and_then(|s| serde_json::from_str::<Vec<Value>>(&s).ok())
        .map(|items| {
            items
                .into_iter()
                .filter_map(|v| match v {
                    Value::String(id) => Some((id, 0)),
                    Value::Object(m) => Some((m.get("id")?.as_str()?.to_owned(), m.get("at").and_then(Value::as_i64).unwrap_or(0))),
                    _ => None,
                })
                .collect()
        })
        .unwrap_or_default();
    history.retain(|(id, _)| id != &tab_id);
    history.push((tab_id.clone(), now));
    let live_now = read_live_tabs(&live_key, now);
    let mut idx = 0;
    while history.len() > MAX_WEB_TAB_WINDOWS && idx < history.len() {
        let (old_id, seen_at) = &history[idx];
        let protected = old_id == &tab_id
            || old_id == &base_id
            || Some(old_id.as_str()) == last_id.as_deref()
            || live_now.contains_key(old_id)
            || now.saturating_sub(*seen_at) < STALE_TAB_GRACE_MS;
        if protected {
            idx += 1;
            continue;
        }
        let (old, _) = history.remove(idx);
        host::storage_forget_web_window(&old);
    }
    let hist_json: Vec<Value> = history.into_iter().map(|(id, at)| serde_json::json!({ "id": id, "at": at })).collect();
    host::storage_set_json("opencode.settings", &hist_key, &Value::Array(hist_json));
    tab_id
}
/// The windows a launch opens, in order, and whether the profile is new (no list was ever
/// saved): the ids saved at the last quit, else one new id.
///
/// A list saved EMPTY is a profile that lost its windows. The builds of 23 to 25 Nov 2026 wrote
/// it when the last window closed by its close button or Alt+F4 (the quit hook wrote the list
/// after the close hook had taken the window off it), and every launch after one opened a new
/// window and left the last one's rows where they were. Such a launch takes back the window
/// made last that has tabs ([`orphaned`]); the others are kept as closed windows, to reopen
/// (`reopen::keep_orphans`), so none stays in the boot record. A profile whose list is not empty
/// may hold lost windows too (its last quit kept the list): `reopen::sweep_lost` takes those
/// once the first frame is up.
pub fn launch_ids() -> (Vec<String>, bool) {
    let saved = saved_ids();
    let fresh = saved.is_none();
    host::onboarding_init(!fresh);
    // Taken, not cloned: `ids` only grows from the saved list, so a changed length is a changed
    // list.
    let mut ids = saved.unwrap_or_default();
    let before = ids.len();
    if !fresh && ids.is_empty() {
        let mut left = orphaned();
        if let Some(at) = left.iter().position(|(_, tabs)| *tabs > 0) {
            ids.push(left.remove(at).0);
            rune::marks::mark("window.adopted");
        }
        if !left.is_empty() {
            super::reopen_impl::keep_orphans(left.into_iter().map(|(id, _)| id).collect(), opencode_platform::wall_ms());
        }
    }
    if ids.is_empty() {
        ids.push(new_id());
    }
    if fresh || ids.len() != before {
        save_ids(&ids);
    }
    (ids, fresh)
}

/// Every window the boot packet has rows for, with how many tabs each holds, the one made last
/// first: an id of ours starts with its time, newest first ([`new_id`]), and one imported from
/// Desktop (a UUID) is older than any of ours. Only asked when the saved list is empty, so each
/// is a window no launch opened again: the one made last is the last run's.
fn orphaned() -> Vec<(String, usize)> {
    let Some(boot) = host::storage_boot_packet() else { return Vec::new() };
    let mut names = boot.window_namespaces();
    names.sort_unstable();
    names.dedup();
    let mut windows: Vec<(String, usize)> = names
        .into_iter()
        .filter_map(|name| {
            let id = name.strip_prefix("opencode.window.")?.strip_suffix(".dat")?;
            let tabs = boot.state(name, "tabs").and_then(count_json_array).unwrap_or(0);
            // Snoozed tabs are the window's tabs too, away for a while.
            let snoozed = boot.state(name, host::snooze_row_key()).map_or(0, host::snooze_count_row);
            Some((id.to_owned(), tabs + snoozed))
        })
        .collect();
    windows.sort_by_key(|(id, _)| !ours(id));
    windows
}

/// Counts elements of a top-level JSON array without allocating a `Vec<Value>`, returning `None`
/// on invalid JSON or non-array input.
pub(super) fn count_json_array(raw: &str) -> Option<usize> {
    struct ArrayLen(usize);
    impl<'de> serde::de::Deserialize<'de> for ArrayLen {
        fn deserialize<D: serde::de::Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
            struct V;
            impl<'de> serde::de::Visitor<'de> for V {
                type Value = ArrayLen;
                fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                    f.write_str("a JSON array")
                }
                fn visit_seq<A: serde::de::SeqAccess<'de>>(self, mut seq: A) -> Result<Self::Value, A::Error> {
                    let mut n = 0usize;
                    while seq.next_element::<StrictIgnored>()?.is_some() {
                        n += 1;
                    }
                    Ok(ArrayLen(n))
                }
            }
            d.deserialize_seq(V)
        }
    }
    serde_json::from_str::<ArrayLen>(raw).ok().map(|a| a.0)
}

/// Whether this app made window id `id` ([`new_id`]: 12 hex digits of its time, newest first,
/// then 14 more characters). One imported from Desktop is a UUID.
pub(super) fn ours(id: &str) -> bool {
    id.len() == 26 && id.as_bytes()[..12].iter().all(u8::is_ascii_hexdigit)
}

/// Whether window `id` was made before the id `mark` was: ours sort newest first, and an
/// imported one is older than any of ours.
#[cfg(not(target_arch = "wasm32"))]
pub(super) fn made_before(id: &str, mark: &str) -> bool {
    !ours(id) || id > mark
}

/// Sets `key` of window `id`'s namespace (`Null` removes it), serializing JSON off the UI thread.
/// An unchanged value writes nothing.
pub fn save(id: &str, key: &str, value: &Value) {
    if id.is_empty() {
        return;
    }
    let ns = opencode_storage::window_namespace(id);
    match value {
        Value::Null => host::storage_delete(&ns, key),
        v => host::storage_set_json_owned(&ns, key, v.clone()),
    }
}

/// Owned variant of [`save`] avoiding a `Value` clone when the caller already built `value`.
pub fn save_owned(id: &str, key: &str, value: Value) {
    if id.is_empty() {
        return;
    }
    let ns = opencode_storage::window_namespace(id);
    match value {
        Value::Null => host::storage_delete(&ns, key),
        v => host::storage_set_json_owned(&ns, key, v),
    }
}

/// Window `id` closed while others stay open: its rows go (Desktop's `registry.closed`).
#[cfg(not(target_arch = "wasm32"))]
pub fn forget(id: &str) {
    host::storage_forget_window(id);
}

#[cfg(not(target_arch = "wasm32"))]
const LOGICAL_FRAME_KEY: &str = "rune.frameLogical";
#[cfg(not(target_arch = "wasm32"))]
const SETTINGS_LOGICAL_FRAME_KEY: &str = "rune.settingsFrameLogical";

#[cfg(not(target_arch = "wasm32"))]
fn logical_frame_slot(id: &str) -> (String, &'static str) {
    if id == super::registry::SETTINGS_WINDOW_ID {
        ("opencode.settings".to_owned(), SETTINGS_LOGICAL_FRAME_KEY)
    } else {
        (opencode_storage::window_namespace(id), LOGICAL_FRAME_KEY)
    }
}

#[cfg(not(target_arch = "wasm32"))]
pub fn load_frame(id: &str) -> Option<Frame> {
    host::storage_frame(id)
}

/// Loads window `id`'s frame for `displays`, converting once from Electron logical DIPs when
/// seeded from Official Desktop, then fitting it onto the connected displays.
#[cfg(not(target_arch = "wasm32"))]
pub fn load_frame_for(id: &str, displays: &[rune::Display]) -> Option<Frame> {
    let frame = load_frame(id)?;
    if displays.is_empty() {
        return Some(frame);
    }
    let (ns, key) = logical_frame_slot(id);
    let frame = if host::storage_text(&ns, key).as_deref() == Some("true") {
        let physical = super::placement::from_logical(frame, displays);
        save_frame(id, physical);
        physical
    } else {
        frame
    };
    super::placement::fit(frame, displays)
}

/// The key of a window's layout reads in its namespace.
#[cfg(not(target_arch = "wasm32"))]
const LAYOUT: &str = "rune.layout";

/// What window `id`'s view last read from layout (`rune::App::layout_seed`): its next launch's
/// first view is given these rects, so the first frame builds the view once, not twice.
/// `OPENCODE_RUNE_LAYOUT_SEED=off` gives it none (a bench's arm).
#[cfg(not(target_arch = "wasm32"))]
pub fn load_layout(id: &str) -> Option<rune::LayoutSeed> {
    if id.is_empty() || rune::env::var("OPENCODE_RUNE_LAYOUT_SEED").is_some_and(|v| v == "off") {
        return None;
    }
    let raw = host::storage_text(&opencode_storage::window_namespace(id), LAYOUT)?;
    parse_layout_seed(&raw)
}

#[cfg(not(target_arch = "wasm32"))]
fn parse_layout_seed(raw: &str) -> Option<rune::LayoutSeed> {
    use opencode_kit::json::lenient::{
        KeyStr, StrictLenientF64, lenient_arms, strict_drain_map, strict_drain_seq,
    };
    use serde::de::{self, Deserialize, Deserializer, MapAccess, SeqAccess, Visitor};

    fn read_quad<'de, A: SeqAccess<'de>>(mut seq: A) -> Result<Option<[f32; 4]>, A::Error> {
        let mut out = [0.0f32; 4];
        let mut ok = true;
        for slot in &mut out {
            match seq.next_element::<StrictLenientF64>()? {
                Some(StrictLenientF64(Some(v))) => *slot = v as f32,
                Some(StrictLenientF64(None)) => ok = false,
                None => return Ok(None),
            }
        }
        while seq.next_element::<StrictIgnored>()?.is_some() {
            ok = false;
        }
        Ok(ok.then_some(out))
    }

    struct StrictRect4(Option<[f32; 4]>);
    impl<'de> Deserialize<'de> for StrictRect4 {
        fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
            struct V;
            impl<'de> Visitor<'de> for V {
                lenient_arms!(StrictRect4, StrictRect4(None));
                fn visit_seq<A: SeqAccess<'de>>(self, seq: A) -> Result<Self::Value, A::Error> {
                    Ok(StrictRect4(read_quad(seq)?))
                }
                fn visit_map<A: MapAccess<'de>>(self, map: A) -> Result<Self::Value, A::Error> {
                    strict_drain_map(map)?;
                    Ok(StrictRect4(None))
                }
            }
            d.deserialize_any(V)
        }
    }

    struct StrictOptRect4(Option<Option<[f32; 4]>>);
    impl<'de> Deserialize<'de> for StrictOptRect4 {
        fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
            struct V;
            impl<'de> Visitor<'de> for V {
                type Value = StrictOptRect4;
                fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                    f.write_str("null or 4-float rect")
                }
                fn visit_unit<E: de::Error>(self) -> Result<Self::Value, E> {
                    Ok(StrictOptRect4(Some(None)))
                }
                fn visit_none<E: de::Error>(self) -> Result<Self::Value, E> {
                    Ok(StrictOptRect4(Some(None)))
                }
                fn visit_bool<E: de::Error>(self, _: bool) -> Result<Self::Value, E> {
                    Ok(StrictOptRect4(None))
                }
                fn visit_i64<E: de::Error>(self, _: i64) -> Result<Self::Value, E> {
                    Ok(StrictOptRect4(None))
                }
                fn visit_u64<E: de::Error>(self, _: u64) -> Result<Self::Value, E> {
                    Ok(StrictOptRect4(None))
                }
                fn visit_f64<E: de::Error>(self, _: f64) -> Result<Self::Value, E> {
                    Ok(StrictOptRect4(None))
                }
                fn visit_str<E: de::Error>(self, _: &str) -> Result<Self::Value, E> {
                    Ok(StrictOptRect4(None))
                }
                fn visit_seq<A: SeqAccess<'de>>(self, seq: A) -> Result<Self::Value, A::Error> {
                    Ok(StrictOptRect4(read_quad(seq)?.map(Some)))
                }
                fn visit_map<A: MapAccess<'de>>(self, map: A) -> Result<Self::Value, A::Error> {
                    strict_drain_map(map)?;
                    Ok(StrictOptRect4(None))
                }
            }
            d.deserialize_any(V)
        }
    }

    struct StrictRectsMap(Option<Vec<(String, Option<[f32; 4]>)>>);
    impl<'de> Deserialize<'de> for StrictRectsMap {
        fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
            struct V;
            impl<'de> Visitor<'de> for V {
                lenient_arms!(StrictRectsMap, StrictRectsMap(None));
                fn visit_seq<A: SeqAccess<'de>>(self, seq: A) -> Result<Self::Value, A::Error> {
                    strict_drain_seq(seq)?;
                    Ok(StrictRectsMap(None))
                }
                fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Self::Value, A::Error> {
                    let mut entries: Vec<(String, Option<Option<[f32; 4]>>)> =
                        Vec::with_capacity(map.size_hint().unwrap_or(0));
                    while let Some(key) = map.next_key::<String>()? {
                        let rect = map.next_value::<StrictOptRect4>()?.0;
                        if let Some((_, slot)) = entries.iter_mut().find(|(k, _)| *k == key) {
                            *slot = rect;
                        } else {
                            entries.push((key, rect));
                        }
                    }
                    let out = entries
                        .into_iter()
                        .map(|(k, v)| Some((k, v?)))
                        .collect::<Option<Vec<_>>>();
                    Ok(StrictRectsMap(out))
                }
            }
            d.deserialize_any(V)
        }
    }

    struct RootV;
    impl<'de> Visitor<'de> for RootV {
        lenient_arms!(Option<rune::LayoutSeed>, None);
        fn visit_seq<A: SeqAccess<'de>>(self, seq: A) -> Result<Self::Value, A::Error> {
            strict_drain_seq(seq)?;
            Ok(None)
        }
        fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Self::Value, A::Error> {
            let mut view = None;
            let mut rects = None;
            while let Some(KeyStr(key)) = map.next_key::<KeyStr<'de>>()? {
                match &*key {
                    "view" => view = map.next_value::<StrictRect4>()?.0,
                    "rects" => rects = map.next_value::<StrictRectsMap>()?.0,
                    _ => {
                        map.next_value::<StrictIgnored>()?;
                    }
                }
            }
            let Some([w, h, scale, zoom]) = view else {
                return Ok(None);
            };
            let Some(rects) = rects else {
                return Ok(None);
            };
            Ok(Some(rune::LayoutSeed { viewport: [w, h], scale, zoom, rects }))
        }
    }

    let mut de = serde_json::Deserializer::from_str(raw);
    match de.deserialize_any(RootV) {
        Ok(seed) if de.end().is_ok() => seed,
        _ => None,
    }
}
/// The `rune.layout` row [`load_layout`] reads, written straight from the seed: no `Value` tree,
/// no cloned keys. `rects` keeps the seed's order (unique keys, sorted by Rune). Numbers go out
/// widened to `f64`, as a `Value` holds them, so the row's text is what it was.
#[cfg(not(target_arch = "wasm32"))]
#[derive(serde::Serialize)]
struct LayoutRow<'a> {
    view: [f64; 4],
    #[serde(serialize_with = "rects_map")]
    rects: &'a [(String, Option<[f32; 4]>)],
}

#[cfg(not(target_arch = "wasm32"))]
fn rects_map<S: serde::Serializer>(
    rects: &&[(String, Option<[f32; 4]>)],
    s: S,
) -> Result<S::Ok, S::Error> {
    s.collect_map(
        rects
            .iter()
            .map(|(key, rect)| (key, rect.map(|r| r.map(f64::from)))),
    )
}

/// Rune hands them over as the window rests, closes or quits, when they changed.
#[cfg(not(target_arch = "wasm32"))]
pub fn save_layout(id: &str, seed: &rune::LayoutSeed) {
    if id.is_empty() {
        return;
    }
    let row = LayoutRow {
        view: [seed.viewport[0], seed.viewport[1], seed.scale, seed.zoom].map(f64::from),
        rects: &seed.rects,
    };
    if let Ok(text) = serde_json::to_string(&row) {
        host::storage_set(&opencode_storage::window_namespace(id), LAYOUT, text);
    }
}

/// Written behind, as the window settles after a move and as it closes.
#[cfg(not(target_arch = "wasm32"))]
pub fn save_frame(id: &str, frame: Frame) {
    host::storage_set_frame(id, frame);
    let (ns, key) = logical_frame_slot(id);
    if host::storage_text(&ns, key).is_some() {
        host::storage_delete(&ns, key);
    }
}

#[cfg(target_os = "linux")]
const APPEARANCE: &str = "rune.appearance";

/// The desktop's light or dark and reduced motion as the last run saw them
/// (`rune::last_appearance`). Linux asks the desktop portal for them over D-Bus, and a window's
/// first frame draws with these instead of waiting for its answer (a portal that never
/// answered held the first frame for 100 ms).
#[cfg(target_os = "linux")]
pub fn load_appearance() -> Option<rune::Appearance> {
    let raw = host::storage_text("opencode.global.dat", APPEARANCE)?;
    parse_appearance(&raw)
}

#[cfg(target_os = "linux")]
fn parse_appearance(raw: &str) -> Option<rune::Appearance> {
    use opencode_kit::json::lenient::{KeyStr, StrictLenientBool, lenient_arms, strict_drain_seq};
    use serde::de::{Deserializer, MapAccess, SeqAccess, Visitor};

    struct RootV;
    impl<'de> Visitor<'de> for RootV {
        lenient_arms!(Option<rune::Appearance>, None);
        fn visit_seq<A: SeqAccess<'de>>(self, seq: A) -> Result<Self::Value, A::Error> {
            strict_drain_seq(seq)?;
            Ok(None)
        }
        fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Self::Value, A::Error> {
            let mut dark: Option<Option<bool>> = None;
            let mut reduced_motion: Option<bool> = None;
            while let Some(KeyStr(key)) = map.next_key::<KeyStr<'de>>()? {
                match &*key {
                    "dark" => dark = Some(map.next_value::<StrictLenientBool>()?.0),
                    "reducedMotion" => reduced_motion = map.next_value::<StrictLenientBool>()?.0,
                    _ => {
                        map.next_value::<StrictIgnored>()?;
                    }
                }
            }
            Ok(match (dark, reduced_motion) {
                (Some(dark), Some(reduced_motion)) => Some(rune::Appearance { dark, reduced_motion }),
                _ => None,
            })
        }
    }

    let mut de = serde_json::Deserializer::from_str(raw);
    match de.deserialize_any(RootV) {
        Ok(appearance) if de.end().is_ok() => appearance,
        _ => None,
    }
}
/// Rune hands over each answer of the portal's that isn't what it last had, on its own thread.
#[cfg(target_os = "linux")]
pub fn save_appearance(seen: rune::Appearance) {
    host::storage_set_json_owned("opencode.global.dat", APPEARANCE, serde_json::json!({ "dark": seen.dark, "reducedMotion": seen.reduced_motion }));
}
