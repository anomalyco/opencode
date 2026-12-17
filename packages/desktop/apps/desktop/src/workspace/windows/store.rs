//! What each window keeps across launches, in the rows Desktop keeps it in
//! (`packages/desktop/src/main/windows`, `storage/state.ts`): the open windows' ids (`windowIds`
//! in `opencode.settings`), each window's tabs, page, closed tabs and panes (one row per key of
//! `opencode.window.<id>.dat`), each draft its own document, and the window's frame
//! (`window_state`). All of it lives in the app's database (`crate::storage`).

use opencode_kit::json::lenient::StrictIgnored;
use serde_json::Value;

use super::Window;

#[cfg(not(target_arch = "wasm32"))]
pub use opencode_storage::WindowFrame as Frame;

/// The window ids saved at the last quit, in the order they opened; none when no list was
/// ever saved (a fresh profile).
pub fn saved_ids() -> Option<Vec<String>> {
    crate::storage::window_ids()
}

pub fn save_ids(ids: &[String]) {
    crate::storage::save_window_ids(ids);
}

/// A new window's id (Desktop's `randomUUID`).
pub fn new_id() -> String {
    let id = opencode_kit::client::session_id();
    id.strip_prefix("ses_").unwrap_or(&id).to_owned()
}

/// Maximum number of inactive per-tab browser window namespaces retained per server before pruning.
#[cfg(target_arch = "wasm32")]
const MAX_WEB_TAB_WINDOWS: usize = 8;
/// How long a browser tab's live heartbeat stays valid in `localStorage` before considered dead.
#[cfg(target_arch = "wasm32")]
const LIVE_TAB_TTL_MS: i64 = 15_000;
/// Heartbeat interval refreshing this tab's live-tab entry in `localStorage`.
#[cfg(target_arch = "wasm32")]
const LIVE_TAB_HEARTBEAT_MS: i32 = 5_000;
/// Grace window before an inactive sub-tab namespace is eligible for cleanup.
#[cfg(target_arch = "wasm32")]
const STALE_TAB_GRACE_MS: i64 = 60_000;

#[cfg(target_arch = "wasm32")]
thread_local! {
    static WEB_TAB_OWNER: std::cell::RefCell<Option<String>> = const { std::cell::RefCell::new(None) };
}

/// This browser tab's live instance id.
#[cfg(target_arch = "wasm32")]
pub(super) fn web_tab_owner() -> Option<String> {
    WEB_TAB_OWNER.with(|owner| owner.borrow().clone())
}

/// Every fresh live browser tab in the origin's live-tab records: `(window id, owner)`.
#[cfg(target_arch = "wasm32")]
pub(super) fn live_web_tabs(storage: &web_sys::Storage, now: i64) -> Option<Vec<(String, String)>> {
    let mut tabs = Vec::new();
    for index in 0..storage.length().ok()? {
        let key = match storage.key(index) {
            Ok(Some(key)) => key,
            Ok(None) => continue,
            Err(_) => return None,
        };
        if !key.starts_with("opencode.tabs.live.") {
            continue;
        }
        let raw = match storage.get_item(&key) {
            Ok(Some(raw)) => raw,
            Ok(None) => continue,
            Err(_) => return None,
        };
        let map = serde_json::from_str::<serde_json::Map<String, Value>>(&raw).ok()?;
        for (window_id, value) in map {
            let seen = value.get("seen").and_then(Value::as_i64).unwrap_or(0);
            let owner = value.get("owner").and_then(Value::as_str)?;
            if now.saturating_sub(seen) <= LIVE_TAB_TTL_MS {
                tabs.push((window_id, owner.to_owned()));
            }
        }
    }
    Some(tabs)
}

#[cfg(target_arch = "wasm32")]
fn web_page_hidden() -> bool {
    web_sys::window()
        .and_then(|win| js_sys::Reflect::get(&win, &"document".into()).ok())
        .and_then(|doc| js_sys::Reflect::get(&doc, &"hidden".into()).ok())
        .and_then(|v| v.as_bool())
        .unwrap_or(false)
}

#[cfg(target_arch = "wasm32")]
fn event_persisted(event: &wasm_bindgen::JsValue) -> bool {
    js_sys::Reflect::get(event, &"persisted".into()).ok().and_then(|v| v.as_bool()).unwrap_or(false)
}

#[cfg(target_arch = "wasm32")]
fn js_storage(prop: &str) -> Option<wasm_bindgen::JsValue> {
    let win = web_sys::window()?;
    let store = js_sys::Reflect::get(&win, &prop.into()).ok()?;
    (!store.is_null() && !store.is_undefined()).then_some(store)
}

#[cfg(target_arch = "wasm32")]
fn js_storage_get(prop: &str, key: &str) -> Option<String> {
    use wasm_bindgen::JsCast;
    let store = js_storage(prop)?;
    let f: js_sys::Function = js_sys::Reflect::get(&store, &"getItem".into()).ok()?.dyn_into().ok()?;
    f.call1(&store, &key.into()).ok()?.as_string()
}

#[cfg(target_arch = "wasm32")]
fn js_storage_set(prop: &str, key: &str, value: &str) {
    use wasm_bindgen::JsCast;
    let Some(store) = js_storage(prop) else { return };
    if let Ok(f) = js_sys::Reflect::get(&store, &"setItem".into()).and_then(JsCast::dyn_into::<js_sys::Function>) {
        let _ = f.call2(&store, &key.into(), &value.into());
    }
}

#[cfg(target_arch = "wasm32")]
fn read_live_tabs(live_key: &str, now: i64) -> serde_json::Map<String, Value> {
    let mut map = js_storage_get("localStorage", live_key)
        .and_then(|raw| serde_json::from_str::<serde_json::Map<String, Value>>(&raw).ok())
        .unwrap_or_default();
    map.retain(|_, v| {
        let seen = v.get("seen").and_then(Value::as_i64).unwrap_or(0);
        now.saturating_sub(seen) <= LIVE_TAB_TTL_MS
    });
    map
}

#[cfg(target_arch = "wasm32")]
fn claim_live_tab(live_key: &str, window_id: &str, instance_id: &str, now: i64) {
    let mut map = read_live_tabs(live_key, now);
    map.insert(window_id.to_owned(), serde_json::json!({ "owner": instance_id, "seen": now }));
    if let Ok(encoded) = serde_json::to_string(&map) {
        js_storage_set("localStorage", live_key, &encoded);
    }
}

#[cfg(target_arch = "wasm32")]
fn release_live_tab(live_key: &str, window_id: &str, instance_id: &str) {
    let now = js_sys::Date::now() as i64;
    let mut map = read_live_tabs(live_key, now);
    if map.get(window_id).and_then(|v| v.get("owner")).and_then(Value::as_str) == Some(instance_id) {
        map.remove(window_id);
        if let Ok(encoded) = serde_json::to_string(&map) {
            js_storage_set("localStorage", live_key, &encoded);
        }
    }
}

#[cfg(target_arch = "wasm32")]
fn install_live_tab_lifecycle(live_key: String, window_id: String, instance_id: String) {
    use wasm_bindgen::{JsCast, JsValue, closure::Closure};
    let Some(win) = web_sys::window() else { return };
    let (hb_key, hb_win, hb_inst) = (live_key.clone(), window_id.clone(), instance_id.clone());
    let hb = Closure::<dyn FnMut()>::new(move || {
        let now = js_sys::Date::now() as i64;
        claim_live_tab(&hb_key, &hb_win, &hb_inst, now);
        super::web_archive::heartbeat(now, web_page_hidden());
    });
    let _ = win.set_interval_with_callback_and_timeout_and_arguments_0(hb.as_ref().unchecked_ref(), LIVE_TAB_HEARTBEAT_MS);
    hb.forget();
    let (hide_key, hide_win, hide_inst) = (live_key.clone(), window_id.clone(), instance_id.clone());
    let on_hide = Closure::<dyn FnMut(JsValue)>::new(move |event: JsValue| {
        release_live_tab(&hide_key, &hide_win, &hide_inst);
        if !event_persisted(&event) {
            super::web_archive::page_hidden();
        }
    });
    let _ = win.add_event_listener_with_callback("pagehide", on_hide.as_ref().unchecked_ref());
    on_hide.forget();
    let on_show = Closure::<dyn FnMut(JsValue)>::new(move |event: JsValue| {
        claim_live_tab(&live_key, &window_id, &instance_id, js_sys::Date::now() as i64);
        if event_persisted(&event) {
            super::web_archive::page_shown();
        }
    });
    let _ = win.add_event_listener_with_callback("pageshow", on_show.as_ref().unchecked_ref());
    on_show.forget();
}

#[cfg(target_arch = "wasm32")]
fn copy_window_rows(dst_id: &str, rows: std::collections::BTreeMap<String, std::sync::Arc<str>>) {
    if rows.is_empty() {
        return;
    }
    let dst_ns = opencode_storage::window_namespace(dst_id);
    for (k, v) in rows {
        crate::storage::set(&dst_ns, &k, v.to_string());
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
    let hash = super::fnv1a_64(canonical_server.as_bytes());
    let base_id = format!("browser.{hash:016x}");
    let ss_key = format!("opencode.tab_window_id.{hash:016x}");
    let live_key = format!("opencode.tabs.live.{hash:016x}");
    let last_key = format!("browserLastWindow.{hash:016x}");
    let hist_key = format!("browserWindowHistory.{hash:016x}");
    let now = js_sys::Date::now() as i64;
    let instance_id = new_id();
    WEB_TAB_OWNER.with(|owner| *owner.borrow_mut() = Some(instance_id.clone()));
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
            let existing_rows = crate::storage::window_rows(existing);
            if !super::legacy_web::rows_have_tabs(&existing_rows) {
                if !live.contains_key(&base_id) && !super::legacy_web::rows_have_protected_data(&existing_rows) {
                    js_storage_set("sessionStorage", &ss_key, &base_id);
                    target = base_id;
                } else {
                    super::legacy_web::copy_missing_window_rows(
                        existing,
                        &existing_rows,
                        crate::storage::window_rows(&base_id),
                    );
                }
            }
        }
        claim_live_tab(&live_key, &target, &instance_id, now);
        install_live_tab_lifecycle(live_key, target.clone(), instance_id);
        return target;
    }

    // 2. First/primary tab on this server when `browser.<hash>` is not live elsewhere: preserve the
    //    legacy `browser.<hash>` ID so existing users keep all legacy IndexedDB drafts seamlessly.
    if ss_existing.is_none() && !live.contains_key(&base_id) {
        js_storage_set("sessionStorage", &ss_key, &base_id);
        claim_live_tab(&live_key, &base_id, &instance_id, now);
        install_live_tab_lifecycle(live_key, base_id.clone(), instance_id);
        return base_id;
    }

    // 3. Concurrent sibling tab or Duplicate Tab: mint a fresh `browser.<hash>.<sub8>` sub-ID.
    let raw = new_id();
    let suffix = &raw[raw.len().saturating_sub(8)..];
    let tab_id = format!("{base_id}.{suffix}");
    js_storage_set("sessionStorage", &ss_key, &tab_id);
    claim_live_tab(&live_key, &tab_id, &instance_id, now);
    install_live_tab_lifecycle(live_key.clone(), tab_id.clone(), instance_id);

    // Seed initial tabs/layout from the duplicated tab (if Duplicate Tab) or last active server tab.
    let last_id = crate::storage::text_fresh("opencode.settings", &last_key)
        .and_then(|s| serde_json::from_str::<String>(&s).ok().or(Some(s.to_string())))
        .filter(|s| !s.is_empty() && s != &tab_id);
    let source_id = ss_existing.as_deref().or(last_id.as_deref()).unwrap_or(&base_id);
    let mut seed_rows = crate::storage::window_rows(source_id);
    if migrated_legacy && source_id != base_id.as_str() && !super::legacy_web::rows_have_tabs(&seed_rows) {
        seed_rows = crate::storage::window_rows(&base_id);
    }
    copy_window_rows(&tab_id, seed_rows);
    crate::storage::set_json("opencode.settings", &last_key, &Value::String(tab_id.clone()));

    // Maintain a bounded history of sub-tab IDs and prune ONLY stale inactive entries (never any
    // active live sibling tab, `base_id`, `tab_id`, or `last_id`), cleaning up both localStorage
    // rows and obsolete IndexedDB draft documents.
    let mut history: Vec<(String, i64)> = crate::storage::text_fresh("opencode.settings", &hist_key)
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
        crate::storage::forget_web_window(&old);
    }
    let hist_json: Vec<Value> = history.into_iter().map(|(id, at)| serde_json::json!({ "id": id, "at": at })).collect();
    crate::storage::set_json("opencode.settings", &hist_key, &Value::Array(hist_json));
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
    crate::launch::onboarding::initialize_from_launch(!fresh);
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
            super::reopen::keep_orphans(left.into_iter().map(|(id, _)| id).collect(), crate::wall_ms());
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
    let Some(boot) = crate::storage::boot_packet() else { return Vec::new() };
    let mut names = boot.window_namespaces();
    names.sort_unstable();
    names.dedup();
    let mut windows: Vec<(String, usize)> = names
        .into_iter()
        .filter_map(|name| {
            let id = name.strip_prefix("opencode.window.")?.strip_suffix(".dat")?;
            let tabs = boot.state(name, "tabs").and_then(count_json_array).unwrap_or(0);
            // Snoozed tabs are the window's tabs too, away for a while.
            let snoozed = boot.state(name, crate::tabs::snooze::KEY).map_or(0, crate::tabs::snooze::count_row);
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

/// Window `w`'s namespace (`opencode.window.<id>.dat`).
fn namespace(w: &Window) -> String {
    opencode_storage::window_namespace(&w.id)
}

/// Sets `key` of window `w`'s namespace (`Null` removes it), serializing JSON off the UI thread.
/// An unchanged value writes nothing.
pub fn save(w: &Window, key: &str, value: &Value) {
    if w.id.is_empty() {
        return;
    }
    match value {
        Value::Null => crate::storage::delete(&namespace(w), key),
        v => crate::storage::set_json_owned(&namespace(w), key, v.clone()),
    }
}

/// Owned variant of [`save`] avoiding a `Value` clone when the caller already built `value`.
pub fn save_owned(w: &Window, key: &str, value: Value) {
    if w.id.is_empty() {
        return;
    }
    match value {
        Value::Null => crate::storage::delete(&namespace(w), key),
        v => crate::storage::set_json_owned(&namespace(w), key, v),
    }
}

/// Window `id` closed while others stay open: its rows go (Desktop's `registry.closed`).
#[cfg(not(target_arch = "wasm32"))]
pub fn forget(id: &str) {
    crate::storage::forget_window(id);
}

#[cfg(not(target_arch = "wasm32"))]
const LOGICAL_FRAME_KEY: &str = "rune.frameLogical";
#[cfg(not(target_arch = "wasm32"))]
const SETTINGS_LOGICAL_FRAME_KEY: &str = "rune.settingsFrameLogical";

#[cfg(not(target_arch = "wasm32"))]
fn logical_frame_slot(id: &str) -> (String, &'static str) {
    if id == super::SETTINGS_WINDOW_ID {
        ("opencode.settings".to_owned(), SETTINGS_LOGICAL_FRAME_KEY)
    } else {
        (opencode_storage::window_namespace(id), LOGICAL_FRAME_KEY)
    }
}

#[cfg(not(target_arch = "wasm32"))]
pub fn load_frame(id: &str) -> Option<Frame> {
    crate::storage::frame(id)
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
    let frame = if crate::storage::text(&ns, key).as_deref() == Some("true") {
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
    let raw = crate::storage::text(&opencode_storage::window_namespace(id), LAYOUT)?;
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
        crate::storage::set(&opencode_storage::window_namespace(id), LAYOUT, text);
    }
}

/// Written behind, as the window settles after a move and as it closes.
#[cfg(not(target_arch = "wasm32"))]
pub fn save_frame(id: &str, frame: Frame) {
    crate::storage::set_frame(id, frame);
    let (ns, key) = logical_frame_slot(id);
    if crate::storage::text(&ns, key).is_some() {
        crate::storage::delete(&ns, key);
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
    let raw = crate::storage::text("opencode.global.dat", APPEARANCE)?;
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
    crate::storage::set_json_owned("opencode.global.dat", APPEARANCE, serde_json::json!({ "dark": seen.dark, "reducedMotion": seen.reduced_motion }));
}
