//! What the composer and the session header say about the model before the server answers: the
//! models the window's sessions run with, their providers' names, the agents and the configured
//! model, kept in the app's saved state (the boot record) and loaded before the first frame.
//!
//! Without it the first frame knows a session's model only by its ids: the composer's button
//! says `provider-id / model-id` and widens to the names when the catalog lands, the room beside
//! it narrows, and the header's usage button shows a cost (an unknown model's rule) that goes
//! again with the catalog, which moves the title's box. With the server answering in 15 ms that
//! is a jump in the second frame; with none, the ids stay.
//!
//! OpenCode Desktop keeps no such copy: its window shows a splash until its server is ready
//! (`packages/desktop/src/renderer/startup/machine.ts`).
//!
//! It holds what those two places draw from, as the server's lists name it, so the catalog's own
//! loaders read it back: a model's name, efforts, context window and whether its tokens cost
//! money. Not what a list of models needs (what it reads, whether it is free): the
//! server's catalog replaces all of it when it lands.
//!
//! Written with the saved session list (`saved_list`): when the first reads land and as a
//! window hides, closes or quits.

use std::borrow::Cow;
#[cfg(not(target_arch = "wasm32"))]
use std::sync::{Mutex, PoisonError};

use opencode_kit::json::lenient::{KeyStr, LenientStr, LenientU64, drain_seq, lenient_arms, map_visitor, seq_visitor};
use opencode_kit::model::{ModelRef, SessionInfo};
#[cfg(not(target_arch = "wasm32"))]
use opencode_pickers::PickerCatalog;
use opencode_pickers::Pickers;
use rustc_hash::FxHashMap;
use serde::de::{Deserializer, IgnoredAny, MapAccess, SeqAccess, Visitor};
use serde_json::{Value, json, value::RawValue};

use crate::App;

/// Desktop's global storage name: what every window shares, all of it in the boot record.
const GLOBAL: &str = "opencode.global.dat";
const KEY: &str = "rune.launch.catalog";
const VERSION: u64 = 1;
/// More models than a window's tabs run with.
const MODELS: usize = 16;

/// Pure-`Send` pre-decoded `rune.launch.catalog` payload staged by `PrewarmedWindowBoot`.
///
/// Only the extracted `PickerCatalog` (`Arc`-backed active slices and LRU entries) and optional
/// materialized `/api/config` `Value` cross threads; the scratch `Pickers` wrapper (holding
/// `!Send` UI caches) stays on and drops on the prewarm thread.
#[cfg(not(target_arch = "wasm32"))]
pub(crate) struct PrewarmedCatalog {
    server_base: String,
    catalog: PickerCatalog,
    config: Option<Value>,
}

#[cfg(not(target_arch = "wasm32"))]
static PREWARMED_CATALOG: Mutex<Option<PrewarmedCatalog>> = Mutex::new(None);

/// Pure-`Send` decode of `rune.launch.catalog` ahead of `App::new_window` with zero `app_meta` or
/// cross-server cache mutations until [`restore`] confirms eligibility on the UI thread.
#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn prewarm(server_base: &str) -> Option<PrewarmedCatalog> {
    let (storage_key, server_id) = super::scope(server_base, KEY);
    let raw = crate::storage::text(GLOBAL, &storage_key)?;
    let saved = parse_saved_catalog(&raw)
        .filter(|p| p.v == Some(VERSION) && p.server.as_deref() == Some(server_id.as_str()))?;
    let mut pickers = Pickers::default();
    let config = load_sections(&mut pickers, &saved);
    let catalog = std::mem::take(&mut *pickers.catalog);
    Some(PrewarmedCatalog { server_base: server_base.to_owned(), catalog, config })
}

#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn stage_prewarmed(catalog: PrewarmedCatalog) {
    let mut guard = PREWARMED_CATALOG.lock().unwrap_or_else(PoisonError::into_inner);
    *guard = Some(catalog);
}

#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn clear_prewarmed() {
    let mut guard = PREWARMED_CATALOG.lock().unwrap_or_else(PoisonError::into_inner);
    *guard = None;
}

#[cfg(not(target_arch = "wasm32"))]
fn take_prewarmed(server_base: &str) -> Option<(PickerCatalog, Option<Value>)> {
    let mut guard = PREWARMED_CATALOG.lock().unwrap_or_else(PoisonError::into_inner);
    guard.take().filter(|p| p.server_base == server_base).map(|p| (p.catalog, p.config))
}

struct SavedCatalog<'de> {
    v: Option<u64>,
    server: Option<Cow<'de, str>>,
    providers: Option<&'de RawValue>,
    config: Option<&'de RawValue>,
    models: Option<&'de RawValue>,
    agents: Option<&'de RawValue>,
}

/// Streams the top-level `rune.launch.catalog` JSON object without building an outer
/// `serde_json::Value` DOM, rejecting non-object envelopes (such as positional arrays) and
/// borrowing section slices directly from the boot-packet `Arc<str>`.
fn parse_saved_catalog(raw: &str) -> Option<SavedCatalog<'_>> {
    struct V;
    impl<'de> Visitor<'de> for V {
        lenient_arms!(Option<SavedCatalog<'de>>, None);
        fn visit_seq<A: SeqAccess<'de>>(self, seq: A) -> Result<Self::Value, A::Error> {
            drain_seq(seq)?;
            Ok(None)
        }
        fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Self::Value, A::Error> {
            let mut v = None;
            let mut server = None;
            let mut providers = None;
            let mut config = None;
            let mut models = None;
            let mut agents = None;
            while let Some(KeyStr(key)) = map.next_key::<KeyStr<'de>>()? {
                match &*key {
                    "v" => v = map.next_value::<LenientU64>()?.0,
                    "server" => server = map.next_value::<LenientStr<'de>>()?.0,
                    "providers" => providers = Some(map.next_value::<&'de RawValue>()?),
                    "config" => config = Some(map.next_value::<&'de RawValue>()?),
                    "models" => models = Some(map.next_value::<&'de RawValue>()?),
                    "agents" => agents = Some(map.next_value::<&'de RawValue>()?),
                    _ => {
                        map.next_value::<IgnoredAny>()?;
                    }
                }
            }
            Ok(Some(SavedCatalog { v, server, providers, config, models, agents }))
        }
    }

    let mut de = serde_json::Deserializer::from_str(raw);
    let payload = de.deserialize_any(V).ok()??;
    de.end().ok()?;
    Some(payload)
}

/// Streams a saved `/api/config` slice without building a `Value` DOM to detect decoded plugin
/// option keys (`plugin_options`, `pluginOptions`, `plugin`, `plugins`), including `\uXXXX`-escaped
/// keys, matching `app_meta::update_from_config`.
fn config_has_plugin_options(raw: &str) -> bool {
    fn is_plugin_key(k: &str) -> bool {
        matches!(k, "plugin_options" | "pluginOptions" | "plugin" | "plugins")
    }

    struct DocScan(bool);
    map_visitor!('de, DocScan, DocScan(false), |map| {
        let mut found = false;
        while let Some(KeyStr(key)) = map.next_key::<KeyStr<'de>>()? {
            if is_plugin_key(&key) {
                found = true;
            }
            map.next_value::<IgnoredAny>()?;
        }
        Ok(DocScan(found))
    });

    struct EntryScan(bool);
    map_visitor!('de, EntryScan, EntryScan(false), |map| {
        let (mut is_document, mut top_has, mut info_has) = (false, false, false);
        while let Some(KeyStr(key)) = map.next_key::<KeyStr<'de>>()? {
            match &*key {
                "type" => is_document = map.next_value::<LenientStr<'de>>()?.0.as_deref() == Some("document"),
                "info" => info_has = map.next_value::<DocScan>()?.0,
                k if is_plugin_key(k) => {
                    top_has = true;
                    map.next_value::<IgnoredAny>()?;
                }
                _ => {
                    map.next_value::<IgnoredAny>()?;
                }
            }
        }
        Ok(EntryScan(if is_document { info_has } else { top_has }))
    });

    fn scan_seq<'de, A: SeqAccess<'de>>(seq: &mut A) -> Result<bool, A::Error> {
        let mut found = false;
        while let Some(EntryScan(hit)) = seq.next_element::<EntryScan>()? {
            found |= hit;
        }
        Ok(found)
    }

    struct DataSeq(bool);
    seq_visitor!('de, DataSeq, DataSeq(false), |seq| {
        Ok(DataSeq(scan_seq(&mut seq)?))
    });

    struct RootV;
    impl<'de> Visitor<'de> for RootV {
        lenient_arms!(bool, false);
        fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<Self::Value, A::Error> {
            scan_seq(&mut seq)
        }
        fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Self::Value, A::Error> {
            let mut found = false;
            while let Some(KeyStr(key)) = map.next_key::<KeyStr<'de>>()? {
                if &*key == "data" {
                    found = map.next_value::<DataSeq>()?.0;
                } else {
                    map.next_value::<IgnoredAny>()?;
                }
            }
            Ok(found)
        }
    }

    let mut de = serde_json::Deserializer::from_str(raw);
    match de.deserialize_any(RootV) {
        Ok(found) if de.end().is_ok() => found,
        _ => false,
    }
}

/// Loads the four catalog sections into `pickers` without touching global `app_meta`, returning
/// the materialized `/api/config` `Value` only when decoded plugin option keys are present.
fn load_sections(pickers: &mut Pickers, saved: &SavedCatalog<'_>) -> Option<Value> {
    pickers.load_providers_str(saved.providers.map_or("null", RawValue::get));
    let config_raw = saved.config.map_or("null", RawValue::get);
    pickers.load_config_str(config_raw);
    // `save` only stores `{ type: "document", info: { model } }` (never plugin options), so only
    // materialize a `Value` for `app_meta` if a saved document carries decoded plugin option keys.
    let config = config_has_plugin_options(config_raw)
        .then(|| serde_json::from_str(config_raw).unwrap_or(Value::Null));
    pickers.load_models_str(saved.models.map_or("null", RawValue::get));
    pickers.load_agents_str(saved.agents.map_or("null", RawValue::get));
    config
}

/// Before the first frame of a window whose server answers after it: the saved catalog.
pub(crate) fn restore(s: &mut App) {
    if !s.persists() || !crate::servers::runtime::active(s).is_sidecar() || !s.composer_ext.pickers.catalog.models.is_empty() {
        #[cfg(not(target_arch = "wasm32"))]
        clear_prewarmed();
        return;
    }
    let crate::Source::Live { server, .. } = &*s.source else {
        #[cfg(not(target_arch = "wasm32"))]
        clear_prewarmed();
        return;
    };
    #[cfg(not(target_arch = "wasm32"))]
    if let Some((catalog, config)) = take_prewarmed(&server.base)
        && !s.composer_ext.pickers.models_loaded()
        && !s.composer_ext.pickers.catalog_untracked().has_inactive_lru()
    {
        rune::marks::mark("state.catalog");
        *s.composer_ext.pickers.catalog = catalog;
        crate::plugin_host::services::app_meta::update_from_config(config.as_ref().unwrap_or(&Value::Null));
        return;
    }
    let (storage_key, server_id) = super::scope(&server.base, KEY);
    let Some(raw) = crate::storage::text(GLOBAL, &storage_key) else {
        return;
    };
    let Some(saved) = parse_saved_catalog(&raw)
        .filter(|p| p.v == Some(VERSION) && p.server.as_deref() == Some(server_id.as_str()))
    else {
        return;
    };
    rune::marks::mark("state.catalog");
    let config = load_sections(&mut s.composer_ext.pickers, &saved);
    crate::plugin_host::services::app_meta::update_from_config(config.as_ref().unwrap_or(&Value::Null));
}

/// Keeps what the window's sessions run with, for the next launch. Only from a catalog the
/// server gave: a window still showing the saved list writes nothing.
pub(crate) fn save(s: &App) {
    let own = crate::servers::runtime::active(s);
    let pickers = &s.composer_ext.pickers;
    let catalog = &*pickers.catalog;
    if !s.persists() || !own.is_sidecar() || s.launch.lists_saved(own.as_str()) || !matches!(s.launch.phase(own.as_str()), Some(super::super::Phase::Connected)) || catalog.models.is_empty() {
        return;
    }
    let crate::Source::Live { server, .. } = &*s.source else { return };
    // Prioritize the active pick, what a new session would start with, and recent picks before
    // other tabs so their base/speed pairs are not crowded out, reserving each pair atomically
    // against `MODELS` so a base model is never queued without its speed variant.
    let mut wanted: Vec<&opencode_kit::model::Model> = Vec::with_capacity(MODELS);
    let mut want = |m: ModelRef| {
        if m.id.is_empty() {
            return;
        }
        let Some(entry) = catalog.models.find_ref(&m.provider, &m.id) else {
            return;
        };
        let base = catalog
            .models
            .speed(&entry.key)
            .filter(|sp| !sp.base.is_empty() && sp.base.as_str() != entry.id())
            .and_then(|sp| catalog.models.find_ref(entry.provider(), &sp.base));
        let missing_base = base.filter(|b| !wanted.iter().any(|w| w.id() == b.id() && w.provider() == b.provider()));
        let missing_entry = !wanted.iter().any(|w| w.id() == entry.id() && w.provider() == entry.provider());
        let needed = usize::from(missing_base.is_some()) + usize::from(missing_entry);
        if needed == 0 || wanted.len() + needed > MODELS {
            return;
        }
        if let Some(b) = missing_base {
            wanted.push(b);
        }
        if missing_entry {
            wanted.push(entry);
        }
    };
    want(crate::pickers::PickerHost::selection(s).model);
    pickers.fallback_model().into_iter().for_each(&mut want);
    let connected = |provider: &str| catalog.provider_order.is_empty() || catalog.provider_order.iter().any(|p| p == provider);
    for key in &pickers.prefs.recent {
        let std_key = pickers.standard_key(key);
        if let Some(m) = catalog.models.find_key(&std_key).filter(|m| connected(m.provider())) {
            want(pickers.with_remembered_speed(ModelRef {
                id: m.id().to_owned(),
                provider: m.provider().to_owned(),
                variant: String::new(),
            }));
        }
    }
    let tabs = &*s.tabs;
    let sessions = &*s.sessions;
    if !sessions.is_empty() && tabs.iter().any(|t| !t.is_draft()) {
        let mut sessions_by_id: FxHashMap<&str, &SessionInfo> =
            FxHashMap::with_capacity_and_hasher(sessions.len(), Default::default());
        for info in sessions {
            // Keep first-occurrence semantics matching `Iterator::find`.
            sessions_by_id.entry(info.id.as_str()).or_insert(info);
        }
        for tab in tabs.iter().filter(|t| !t.is_draft()) {
            if let Some(info) = sessions_by_id.get(tab.id.as_str())
                && let Some(m) = info.model.as_deref()
            {
                want(m.clone());
            }
        }
    }
    catalog.configured.iter().cloned().for_each(&mut want);
    let mut agents: Vec<&String> = catalog.agent_models.keys().collect();
    agents.sort();
    agents
        .into_iter()
        .filter_map(|a| catalog.agent_models.get(a))
        .cloned()
        .map(|m| pickers.with_remembered_speed(m))
        .for_each(&mut want);
    let paid = |m: &opencode_kit::model::Model| catalog.paid.contains(&m.key);
    let models: Vec<Value> = wanted
        .into_iter()
        .map(|m| {
            let mut v = json!({
                "id": m.id(),
                "providerID": m.provider(),
                "name": if m.latest() { format!("{} (latest)", m.name) } else { m.name.to_string() },
                "variants": m.variants.iter().map(|id| json!({ "id": id })).collect::<Vec<_>>(),
                // Whether its tokens cost money is all the header's usage asks of the cost, and
                // whether its input does all that makes one of OpenCode's models free.
                "cost": [{ "input": if paid(m) && !m.free() { 1.0 } else { 0.0 }, "output": if paid(m) { 1.0 } else { 0.0 } }],
            });
            if let Some(id) = m.default_variant() {
                v["experimental"] = json!({ "defaultVariant": id });
            }
            if let Some(context) = catalog.limits.get(&m.key) {
                v["limit"] = json!({ "context": context });
            }
            if let Some(sp) = catalog.models.speed(&m.key) {
                v["speed"] = json!({ "base": sp.base, "id": sp.id, "faster": sp.faster });
            }
            v
        })
        .collect();
    if models.is_empty() {
        return;
    }
    let providers: Vec<Value> = catalog.provider_order.iter().map(|id| json!({ "id": id, "name": catalog.providers.get(id).unwrap_or(id) })).collect();
    let agents: Vec<Value> = catalog
        .agents
        .iter()
        .map(|id| match catalog.agent_models.get(id) {
            Some(m) => json!({ "id": id, "model": { "id": m.id, "providerID": m.provider, "variant": m.variant } }),
            None => json!({ "id": id }),
        })
        .collect();
    let config: Vec<Value> = catalog
        .configured
        .iter()
        .map(|m| json!({ "type": "document", "info": { "model": { "providerID": m.provider, "model": m.id, "variant": m.variant } } }))
        .collect();
    let (storage_key, server_id) = super::scope(&server.base, KEY);
    let value = json!({ "v": VERSION, "server": server_id.as_str(), "providers": providers, "config": config, "models": models, "agents": agents });
    // Serialize off-UI (`storage::set_json_owned`); unchanged catalogs still write nothing, and
    // `json_writer` drains synchronously on shutdown flushes (`Quit`/`SessionEnd`/`UpdateRestart`).
    crate::storage::set_json_owned(GLOBAL, &storage_key, value);
}

/// Evicts the consumed `rune.launch.catalog` boot row from storage RAM once post-boot reads
/// complete, keeping its persisted SQLite/`localStorage` copy intact for the next launch.
pub(crate) fn evict(server_base: &str) {
    let (storage_key, _) = super::scope(server_base, KEY);
    crate::storage::with_storage(move |st| {
        let _ = st.evict_cold_state(GLOBAL, &storage_key);
    });
}
