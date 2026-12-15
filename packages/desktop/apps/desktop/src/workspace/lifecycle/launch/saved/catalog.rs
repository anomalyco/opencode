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

use opencode_kit::json::lenient::{KeyStr, LenientStr, LenientU64, drain_seq, lenient_arms, map_visitor, seq_visitor};
use opencode_kit::model::ModelRef;
use serde::de::{Deserializer, IgnoredAny, MapAccess, SeqAccess, Visitor};
use serde_json::{Value, json, value::RawValue};

use crate::App;

/// Desktop's global storage name: what every window shares, all of it in the boot record.
const GLOBAL: &str = "opencode.global.dat";
const KEY: &str = "rune.launch.catalog";
const VERSION: u64 = 1;
/// More models than a window's tabs run with.
const MODELS: usize = 16;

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

/// Before the first frame of a window whose server answers after it: the saved catalog.
pub(crate) fn restore(s: &mut App) {
    if !s.persists() || !crate::servers::runtime::active(s).is_sidecar() || !s.composer_ext.pickers.catalog.models.is_empty() {
        return;
    }
    let crate::Source::Live { server, .. } = &*s.source else { return };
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
    let pickers = &mut s.composer_ext.pickers;
    pickers.load_providers_str(saved.providers.map_or("null", RawValue::get));
    let config_raw = saved.config.map_or("null", RawValue::get);
    pickers.load_config_str(config_raw);
    // `save` only stores `{ type: "document", info: { model } }` (never plugin options), so only
    // materialize a `Value` for `app_meta` if a saved document carries decoded plugin option keys.
    if config_has_plugin_options(config_raw) {
        let config = serde_json::from_str(config_raw).unwrap_or(Value::Null);
        crate::plugin_host::services::app_meta::update_from_config(&config);
    } else {
        crate::plugin_host::services::app_meta::update_from_config(&Value::Null);
    }
    pickers.load_models_str(saved.models.map_or("null", RawValue::get));
    pickers.load_agents_str(saved.agents.map_or("null", RawValue::get));
}

/// Keeps what the window's sessions run with, for the next launch. Only from a catalog the
/// server gave: a window still showing the saved list writes nothing.
pub(crate) fn save(s: &App) {
    let own = crate::servers::runtime::active(s);
    let pickers = &s.composer_ext.pickers;
    let catalog = &*pickers.catalog;
    if !s.persists() || !own.is_sidecar() || s.launch.saved_list.is_some() || !matches!(s.launch.phase(own.as_str()), Some(super::super::Phase::Connected)) || catalog.models.is_empty() {
        return;
    }
    let crate::Source::Live { server, .. } = &*s.source else { return };
    // The models on screen first: the open session's pick, the tabs' sessions', then what a new
    // session would start with.
    let mut wanted: Vec<ModelRef> = Vec::new();
    let mut want = |m: ModelRef| {
        let m = pickers.resolve_model_ref(&m);
        if !m.id.is_empty() && !wanted.iter().any(|w| w.id == m.id && w.provider == m.provider) {
            wanted.push(m);
        }
    };
    want(crate::pickers::PickerHost::selection(s).model);
    for tab in s.tabs.iter().filter(|t| !t.is_draft()) {
        if let Some(info) = s.sessions.iter().find(|x| x.id == tab.id)
            && let Some(m) = info.model.as_deref()
        {
            want(m.clone());
        }
    }
    pickers.fallback_model().into_iter().for_each(&mut want);
    catalog.configured.iter().cloned().for_each(&mut want);
    let mut agents: Vec<&String> = catalog.agent_models.keys().collect();
    agents.sort();
    agents.into_iter().filter_map(|a| catalog.agent_models.get(a)).cloned().for_each(&mut want);
    let paid = |m: &opencode_kit::model::Model| catalog.paid.contains(&m.key);
    let models: Vec<Value> = wanted
        .iter()
        .take(MODELS)
        .filter_map(|m| catalog.models.iter().find(|x| x.id() == m.id && x.provider() == m.provider))
        .map(|m| {
            let variants: Vec<Value> = m
                .variants
                .iter()
                .map(|id| match catalog.models.acp_alias_for_variant(m.provider(), m.id(), id) {
                    Some(acp_id) => json!({ "id": id, "settings": { "acpModelID": acp_id } }),
                    None => json!({ "id": id }),
                })
                .collect();
            let mut v = json!({
                "id": m.id(),
                "providerID": m.provider(),
                "name": if m.latest() { format!("{} (latest)", m.name) } else { m.name.to_string() },
                "variants": variants,
                // Whether its tokens cost money is all the header's usage asks of the cost, and
                // whether its input does all that makes one of OpenCode's models free.
                "cost": [{ "input": if paid(m) && !m.free() { 1.0 } else { 0.0 }, "output": if paid(m) { 1.0 } else { 0.0 } }],
            });
            if m.has_package() {
                v["package"] = json!("native");
            } else if m.has_empty_package() {
                v["package"] = json!("");
            }
            if let Some(context) = catalog.limits.get(&m.key) {
                v["limit"] = json!({ "context": context });
            }
            v
        })
        .collect();
    if models.is_empty() {
        return;
    }
    let providers: Vec<Value> = catalog
        .provider_order
        .iter()
        .map(|id| {
            let mut p = json!({ "id": id, "name": catalog.providers.get(id).unwrap_or(id) });
            if catalog.providers.has_package(id) {
                p["package"] = json!("native");
            } else if catalog.providers.has_empty_package(id) {
                p["package"] = json!("");
            }
            p
        })
        .collect();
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
    // An unchanged catalog writes nothing (`storage::set`).
    crate::storage::set_json(GLOBAL, &storage_key, &value);
}

/// Evicts the consumed `rune.launch.catalog` boot row from storage RAM once post-boot reads
/// complete, keeping its persisted SQLite/`localStorage` copy intact for the next launch.
pub(crate) fn evict(server_base: &str) {
    let (storage_key, _) = super::scope(server_base, KEY);
    crate::storage::with_storage(move |st| {
        let _ = st.evict_cold_state(GLOBAL, &storage_key);
    });
}
