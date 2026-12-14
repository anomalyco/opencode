//! The window's rows, read once as the window opens, in Desktop's mixed-server shape. A window
//! from before that shape was migrated once, as the database took the files in
//! (`opencode_storage::native::import`, MS-1's `migration::window`).

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex, PoisonError};

use opencode_kit::json::lenient::{KeyStr, lenient_arms};
use opencode_kit::servers::TabKey;
use opencode_servers::tabs::{ClosedTab, TabInfo, WindowDoc};
use opencode_storage::Lookup;
use serde::de::{self, Deserialize, Deserializer, MapAccess, SeqAccess, Visitor};
use serde_json::{Map, Value};

use crate::RestoreHost;

static PREWARMED_WINDOW_DOC: Mutex<Option<(String, WindowDoc)>> = Mutex::new(None);

/// Stages a pre-decoded [`WindowDoc`] for `window_id` so the immediately following
/// [`read_window`] call consumes it once without re-reading or re-parsing boot rows.
pub fn stage_prewarmed_window_doc(window_id: String, doc: WindowDoc) {
    let mut guard = PREWARMED_WINDOW_DOC.lock().unwrap_or_else(PoisonError::into_inner);
    *guard = Some((window_id, doc));
}

/// Drops any unconsumed pre-decoded [`WindowDoc`] after window initialization completes.
pub fn clear_prewarmed_window_doc() {
    let mut guard = PREWARMED_WINDOW_DOC.lock().unwrap_or_else(PoisonError::into_inner);
    *guard = None;
}

fn take_prewarmed_window_doc(window_id: &str) -> Option<WindowDoc> {
    let mut guard = PREWARMED_WINDOW_DOC.lock().unwrap_or_else(PoisonError::into_inner);
    if guard.as_ref().is_some_and(|(id, _)| id == window_id) {
        guard.take().map(|(_, doc)| doc)
    } else {
        None
    }
}

/// Lazy window rows loaded once persistent storage is ready (`hydrate_restore`), avoiding a full
/// namespace DOM re-parse and `WindowDoc::from_json` deep-clone of already-restored rows.
pub(crate) struct HydrationRows {
    pub(crate) closed: Vec<ClosedTab>,
    pub(crate) unread_closed: Vec<Value>,
    pub(crate) closed_drafts: Value,
    pub(crate) side_rest: Value,
    pub(crate) browser_tabs_rest: Value,
    pub(crate) browser_tabs_icons: Value,
}

/// What window `host` saved, in Desktop's mixed-server shape (`WindowDoc`): every row of its
/// namespace, and the shown draft if it is already in memory (before storage is ready, only the
/// shown one; [`window_drafts`] brings the rest).
pub fn load_window_raw(host: &dyn RestoreHost) -> Value {
    let window_id = host.window_id();
    if window_id.is_empty() {
        return Value::Object(Map::new());
    }
    let mut doc: Map<String, Value> = host
        .storage_window_rows(window_id)
        .into_iter()
        .filter_map(|(k, v)| Some((k, serde_json::from_str(&v).ok()?)))
        .collect();
    let mut drafts = Map::new();
    if let Some(key) = doc.get("tabs.recent").and_then(|r| r["key"].as_str()).and_then(TabKey::parse)
        && let Lookup::Ready(Some(text)) = host.storage_doc(&opencode_storage::draft_document(window_id, &key.encode()))
        && let Ok(v) = serde_json::from_str(&text)
    {
        drafts.insert(key.encode(), v);
    }
    doc.insert("drafts".into(), Value::Object(drafts));
    Value::Object(doc)
}

/// Pure-`Send` decode of a window's active boot rows (`tabs`, `tabs.info`, `tabs.closed`,
/// `tabs.recent`, `lastActiveUrl`, `side`, and the shown draft). When `"tabs.closed"` is absent
/// (native stage-A boot packets omit it via `LAZY_KEYS`), `closed` and `unread_closed` stay empty
/// until [`crate::hydrate_restore`]; when present (for example `wasm32` or hydrated storage), it
/// streams directly with zero `Value` DOM for known closed tabs.
pub fn read_window_from_rows(
    window_id: &str,
    mut rows: BTreeMap<String, Arc<str>>,
    read_doc: impl FnOnce(&str) -> Lookup,
) -> WindowDoc {
    if window_id.is_empty() {
        return WindowDoc::default();
    }
    let (tabs, unread_tabs) = rows
        .remove("tabs")
        .map_or_else(|| (None, Vec::new()), |raw| opencode_servers::tabs::parse_tabs_str(&raw));
    let info = rows
        .remove("tabs.info")
        .map_or_else(Vec::new, |raw| parse_tab_info_map(&raw));
    let (closed, unread_closed) = rows
        .remove("tabs.closed")
        .map_or_else(|| (Vec::new(), Vec::new()), |raw| opencode_servers::tabs::parse_closed_tabs_str(&raw));
    let recent = rows
        .remove("tabs.recent")
        .and_then(|raw| parse_recent_key(&raw));
    let last_active_url = rows
        .remove("lastActiveUrl")
        .and_then(|raw| serde_json::from_str::<String>(&raw).ok());
    let side = rows
        .remove("side")
        .and_then(|raw| serde_json::from_str::<Value>(&raw).ok())
        .filter(|s| !s.is_null());
    let mut drafts = Vec::new();
    if let Some(key) = &recent
        && let Lookup::Ready(Some(text)) = read_doc(&opencode_storage::draft_document(window_id, &key.encode()))
        && let Ok(v) = serde_json::from_str::<Value>(&text)
    {
        drafts.push((key.clone(), v));
    }
    WindowDoc {
        tabs,
        info,
        closed,
        recent,
        last_active_url,
        drafts,
        side,
        legacy: Map::new(),
        rest: Map::new(),
        unread_tabs,
        unread_closed,
    }
}
/// Window `host`'s saved tabs, page, shown draft and panes (its closed tabs and other drafts come
/// in once the storage is ready, [`crate::hydrate_restore`]).
///
/// Decodes only the active boot keys directly from `storage_window_rows`, skipping unreferenced
/// rows (`browser.tabs`, `places`, `tabs.groups`, lazy `*.rest` rows) and moving
/// `side` / shown draft values in place without `WindowDoc::from_json` deep clones.
pub fn read_window(host: &dyn RestoreHost) -> WindowDoc {
    let window_id = host.window_id();
    if window_id.is_empty() {
        return WindowDoc::default();
    }
    if let Some(prewarmed) = take_prewarmed_window_doc(window_id) {
        return prewarmed;
    }
    let rows = host.storage_window_rows(window_id);
    read_window_from_rows(window_id, rows, |key| host.storage_doc(key))
}
/// Reads only the five lazy window rows hydrated after stage-B storage becomes ready.
pub(crate) fn load_hydration_rows(host: &dyn RestoreHost) -> HydrationRows {
    let window_id = host.window_id();
    if window_id.is_empty() {
        return HydrationRows {
            closed: Vec::new(),
            unread_closed: Vec::new(),
            closed_drafts: Value::Null,
            side_rest: Value::Null,
            browser_tabs_rest: Value::Null,
            browser_tabs_icons: Value::Null,
        };
    }
    let mut rows = host.storage_window_rows(window_id);
    let (closed, unread_closed) = rows
        .remove("tabs.closed")
        .map_or_else(|| (Vec::new(), Vec::new()), |raw| opencode_servers::tabs::parse_closed_tabs_str(&raw));
    let parse_or_null = |raw: Option<Arc<str>>| {
        raw.and_then(|text| serde_json::from_str::<Value>(&text).ok())
            .unwrap_or(Value::Null)
    };
    HydrationRows {
        closed,
        unread_closed,
        closed_drafts: parse_or_null(rows.remove("rune.closedDrafts")),
        side_rest: parse_or_null(rows.remove("side.rest")),
        browser_tabs_rest: parse_or_null(rows.remove("browser.tabs.rest")),
        browser_tabs_icons: parse_or_null(rows.remove("browser.tabs.icons")),
    }
}

/// Window `host`'s drafts the storage holds: `(tab key, draft)` for each in memory, and the
/// document keys still on disk to load via [`RestoreHost::storage_load_docs`].
pub fn window_drafts(host: &dyn RestoreHost) -> (Vec<(TabKey, Value)>, Vec<String>) {
    let prefix = format!("{}:draft:", opencode_storage::window_namespace(host.window_id()));
    let (mut ready, mut pending) = (Vec::new(), Vec::new());
    for doc in host.storage_doc_keys(&prefix) {
        let Some(key) = doc.strip_prefix(&prefix).and_then(TabKey::parse) else { continue };
        match host.storage_doc(&doc) {
            Lookup::Ready(Some(text)) => ready.extend(serde_json::from_str(&text).ok().map(|v| (key, v))),
            Lookup::Ready(None) => {}
            Lookup::Pending => pending.push(doc),
        }
    }
    (ready, pending)
}

/// Sets `key` of window `host`'s namespace (`Null` removes it). An unchanged value writes nothing.
pub fn save_window_key(host: &mut dyn RestoreHost, key: &str, value: &Value) {
    let window_id = host.window_id();
    if window_id.is_empty() {
        return;
    }
    let ns = opencode_storage::window_namespace(window_id);
    match value {
        Value::Null => host.storage_delete(&ns, key),
        v => host.storage_set_json(&ns, key, v),
    }
}

/// Owned variant of [`save_window_key`] that hands `value` directly to
/// [`RestoreHost::storage_set_json_owned`] so hosts can serialize JSON off the UI thread.
pub fn save_window_key_owned(host: &mut dyn RestoreHost, key: &str, value: Value) {
    let window_id = host.window_id();
    if window_id.is_empty() {
        return;
    }
    let ns = opencode_storage::window_namespace(window_id);
    match value {
        Value::Null => host.storage_delete(&ns, key),
        v => host.storage_set_json_owned(&ns, key, v),
    }
}

/// Sets (`Some`) or removes (`None`) tab `key`'s draft in window `host`.
pub fn save_window_draft(host: &mut dyn RestoreHost, key: &TabKey, draft: Option<String>) {
    let window_id = host.window_id();
    if !window_id.is_empty() {
        let doc = opencode_storage::draft_document(window_id, &key.encode());
        host.storage_set_doc(&doc, draft);
    }
}

/// Zero-allocation strict JSON drain rejecting lone surrogates and out-of-range numbers.
struct StrictIgnored;

impl<'de> Deserialize<'de> for StrictIgnored {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        struct V;
        impl<'de> Visitor<'de> for V {
            lenient_arms!(StrictIgnored, StrictIgnored);
            fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<Self::Value, A::Error> {
                while seq.next_element::<StrictIgnored>()?.is_some() {}
                Ok(StrictIgnored)
            }
            fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Self::Value, A::Error> {
                while map.next_entry::<StrictIgnored, StrictIgnored>()?.is_some() {}
                Ok(StrictIgnored)
            }
        }
        d.deserialize_any(V)
    }
}

struct StrictLenientString(Option<String>);

impl<'de> Deserialize<'de> for StrictLenientString {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        struct V;
        impl<'de> Visitor<'de> for V {
            type Value = StrictLenientString;
            fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result { f.write_str("any JSON") }
            fn visit_unit<E: de::Error>(self) -> Result<Self::Value, E> { Ok(StrictLenientString(None)) }
            fn visit_none<E: de::Error>(self) -> Result<Self::Value, E> { Ok(StrictLenientString(None)) }
            fn visit_bool<E: de::Error>(self, _: bool) -> Result<Self::Value, E> { Ok(StrictLenientString(None)) }
            fn visit_i64<E: de::Error>(self, _: i64) -> Result<Self::Value, E> { Ok(StrictLenientString(None)) }
            fn visit_u64<E: de::Error>(self, _: u64) -> Result<Self::Value, E> { Ok(StrictLenientString(None)) }
            fn visit_f64<E: de::Error>(self, _: f64) -> Result<Self::Value, E> { Ok(StrictLenientString(None)) }
            fn visit_str<E: de::Error>(self, v: &str) -> Result<Self::Value, E> { Ok(StrictLenientString(Some(v.to_owned()))) }
            fn visit_string<E: de::Error>(self, v: String) -> Result<Self::Value, E> { Ok(StrictLenientString(Some(v))) }
            fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<Self::Value, A::Error> {
                while seq.next_element::<StrictIgnored>()?.is_some() {}
                Ok(StrictLenientString(None))
            }
            fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Self::Value, A::Error> {
                while map.next_entry::<StrictIgnored, StrictIgnored>()?.is_some() {}
                Ok(StrictLenientString(None))
            }
        }
        d.deserialize_any(V)
    }
}

struct StrictLenientBool(Option<bool>);

impl<'de> Deserialize<'de> for StrictLenientBool {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        struct V;
        impl<'de> Visitor<'de> for V {
            type Value = StrictLenientBool;
            fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result { f.write_str("any JSON") }
            fn visit_unit<E: de::Error>(self) -> Result<Self::Value, E> { Ok(StrictLenientBool(None)) }
            fn visit_none<E: de::Error>(self) -> Result<Self::Value, E> { Ok(StrictLenientBool(None)) }
            fn visit_bool<E: de::Error>(self, v: bool) -> Result<Self::Value, E> { Ok(StrictLenientBool(Some(v))) }
            fn visit_i64<E: de::Error>(self, _: i64) -> Result<Self::Value, E> { Ok(StrictLenientBool(None)) }
            fn visit_u64<E: de::Error>(self, _: u64) -> Result<Self::Value, E> { Ok(StrictLenientBool(None)) }
            fn visit_f64<E: de::Error>(self, _: f64) -> Result<Self::Value, E> { Ok(StrictLenientBool(None)) }
            fn visit_str<E: de::Error>(self, _: &str) -> Result<Self::Value, E> { Ok(StrictLenientBool(None)) }
            fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<Self::Value, A::Error> {
                while seq.next_element::<StrictIgnored>()?.is_some() {}
                Ok(StrictLenientBool(None))
            }
            fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Self::Value, A::Error> {
                while map.next_entry::<StrictIgnored, StrictIgnored>()?.is_some() {}
                Ok(StrictLenientBool(None))
            }
        }
        d.deserialize_any(V)
    }
}
struct WireTabInfo(TabInfo);

impl<'de> Deserialize<'de> for WireTabInfo {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        struct V;
        impl<'de> Visitor<'de> for V {
            lenient_arms!(WireTabInfo, WireTabInfo(TabInfo::default()));
            fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<Self::Value, A::Error> {
                while seq.next_element::<StrictIgnored>()?.is_some() {}
                Ok(WireTabInfo(TabInfo::default()))
            }
            fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Self::Value, A::Error> {
                let mut info = TabInfo::default();
                while let Some(KeyStr(key)) = map.next_key::<KeyStr<'de>>()? {
                    match &*key {
                        "title" => info.title = map.next_value::<StrictLenientString>()?.0,
                        "directory" => info.directory = map.next_value::<StrictLenientString>()?.0,
                        "prompted" => info.prompted = map.next_value::<StrictLenientBool>()?.0,
                        _ => {
                            map.next_value::<StrictIgnored>()?;
                        }
                    }
                }
                Ok(WireTabInfo(info))
            }
        }
        d.deserialize_any(V)
    }
}

fn parse_tab_info_map(raw: &str) -> Vec<(TabKey, TabInfo)> {
    struct V;
    impl<'de> Visitor<'de> for V {
        lenient_arms!(Vec<(TabKey, TabInfo)>, Vec::new());
        fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<Self::Value, A::Error> {
            while seq.next_element::<StrictIgnored>()?.is_some() {}
            Ok(Vec::new())
        }
        fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Self::Value, A::Error> {
            let mut out = Vec::with_capacity(map.size_hint().unwrap_or(0));
            while let Some(KeyStr(key)) = map.next_key::<KeyStr<'de>>()? {
                if let Some(tab_key) = TabKey::parse(&key) {
                    let WireTabInfo(info) = map.next_value::<WireTabInfo>()?;
                    out.push((tab_key, info));
                } else {
                    map.next_value::<StrictIgnored>()?;
                }
            }
            Ok(out)
        }
    }

    let mut de = serde_json::Deserializer::from_str(raw);
    match de.deserialize_any(V) {
        Ok(entries) if de.end().is_ok() => entries,
        _ => Vec::new(),
    }
}

fn parse_recent_key(raw: &str) -> Option<TabKey> {
    struct V;
    impl<'de> Visitor<'de> for V {
        lenient_arms!(Option<TabKey>, None);
        fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<Self::Value, A::Error> {
            while seq.next_element::<StrictIgnored>()?.is_some() {}
            Ok(None)
        }
        fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Self::Value, A::Error> {
            let mut recent = None;
            while let Some(KeyStr(key)) = map.next_key::<KeyStr<'de>>()? {
                if &*key == "key" {
                    recent = map
                        .next_value::<StrictLenientString>()?
                        .0
                        .as_deref()
                        .and_then(TabKey::parse);
                } else {
                    map.next_value::<StrictIgnored>()?;
                }
            }
            Ok(recent)
        }
    }

    let mut de = serde_json::Deserializer::from_str(raw);
    match de.deserialize_any(V) {
        Ok(key) if de.end().is_ok() => key,
        _ => None,
    }
}
