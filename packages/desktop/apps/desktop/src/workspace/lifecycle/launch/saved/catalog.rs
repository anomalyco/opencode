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
use std::fmt;

use opencode_kit::model::ModelRef;
use serde::de::{self, Deserializer, IgnoredAny, MapAccess, SeqAccess, Visitor};
use serde_json::{Value, json, value::RawValue};

use crate::App;

/// Desktop's global storage name: what every window shares, all of it in the boot record.
const GLOBAL: &str = "opencode.global.dat";
const KEY: &str = "rune.launch.catalog";
const VERSION: u64 = 1;
/// More models than a window's tabs run with.
const MODELS: usize = 16;

fn drain_seq<'de, A: SeqAccess<'de>>(mut seq: A) -> Result<(), A::Error> {
    while seq.next_element::<IgnoredAny>()?.is_some() {}
    Ok(())
}

fn drain_map<'de, A: MapAccess<'de>>(mut map: A) -> Result<(), A::Error> {
    while map.next_entry::<IgnoredAny, IgnoredAny>()?.is_some() {}
    Ok(())
}

macro_rules! lenient_arms {
    ($ty:ty, $default:expr) => {
        type Value = $ty;
        fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
            f.write_str("any JSON value")
        }
        fn visit_bool<E: de::Error>(self, _: bool) -> Result<$ty, E> { Ok($default) }
        fn visit_i64<E: de::Error>(self, _: i64) -> Result<$ty, E> { Ok($default) }
        fn visit_u64<E: de::Error>(self, _: u64) -> Result<$ty, E> { Ok($default) }
        fn visit_f64<E: de::Error>(self, _: f64) -> Result<$ty, E> { Ok($default) }
        fn visit_str<E: de::Error>(self, _: &str) -> Result<$ty, E> { Ok($default) }
        fn visit_none<E: de::Error>(self) -> Result<$ty, E> { Ok($default) }
        fn visit_unit<E: de::Error>(self) -> Result<$ty, E> { Ok($default) }
    };
}

struct KeyStr<'de>(Cow<'de, str>);

impl<'de> de::Deserialize<'de> for KeyStr<'de> {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        struct V;
        impl<'de> Visitor<'de> for V {
            type Value = KeyStr<'de>;
            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("a JSON object key")
            }
            fn visit_borrowed_str<E: de::Error>(self, v: &'de str) -> Result<Self::Value, E> {
                Ok(KeyStr(Cow::Borrowed(v)))
            }
            fn visit_str<E: de::Error>(self, v: &str) -> Result<Self::Value, E> {
                Ok(KeyStr(Cow::Owned(v.to_owned())))
            }
            fn visit_string<E: de::Error>(self, v: String) -> Result<Self::Value, E> {
                Ok(KeyStr(Cow::Owned(v)))
            }
        }
        d.deserialize_str(V)
    }
}

struct LenientU64(Option<u64>);

impl<'de> de::Deserialize<'de> for LenientU64 {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        struct V;
        impl<'de> Visitor<'de> for V {
            type Value = LenientU64;
            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("any JSON value")
            }
            fn visit_u64<E: de::Error>(self, v: u64) -> Result<Self::Value, E> { Ok(LenientU64(Some(v))) }
            fn visit_i64<E: de::Error>(self, v: i64) -> Result<Self::Value, E> { Ok(LenientU64(u64::try_from(v).ok())) }
            fn visit_bool<E: de::Error>(self, _: bool) -> Result<Self::Value, E> { Ok(LenientU64(None)) }
            fn visit_f64<E: de::Error>(self, _: f64) -> Result<Self::Value, E> { Ok(LenientU64(None)) }
            fn visit_str<E: de::Error>(self, _: &str) -> Result<Self::Value, E> { Ok(LenientU64(None)) }
            fn visit_none<E: de::Error>(self) -> Result<Self::Value, E> { Ok(LenientU64(None)) }
            fn visit_unit<E: de::Error>(self) -> Result<Self::Value, E> { Ok(LenientU64(None)) }
            fn visit_seq<A: SeqAccess<'de>>(self, seq: A) -> Result<Self::Value, A::Error> {
                drain_seq(seq)?;
                Ok(LenientU64(None))
            }
            fn visit_map<A: MapAccess<'de>>(self, map: A) -> Result<Self::Value, A::Error> {
                drain_map(map)?;
                Ok(LenientU64(None))
            }
        }
        d.deserialize_any(V)
    }
}

struct LenientStr<'de>(Option<Cow<'de, str>>);

impl<'de> de::Deserialize<'de> for LenientStr<'de> {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        struct V;
        impl<'de> Visitor<'de> for V {
            type Value = LenientStr<'de>;
            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("any JSON value")
            }
            fn visit_borrowed_str<E: de::Error>(self, v: &'de str) -> Result<Self::Value, E> {
                Ok(LenientStr(Some(Cow::Borrowed(v))))
            }
            fn visit_str<E: de::Error>(self, v: &str) -> Result<Self::Value, E> {
                Ok(LenientStr(Some(Cow::Owned(v.to_owned()))))
            }
            fn visit_string<E: de::Error>(self, v: String) -> Result<Self::Value, E> {
                Ok(LenientStr(Some(Cow::Owned(v))))
            }
            fn visit_bool<E: de::Error>(self, _: bool) -> Result<Self::Value, E> { Ok(LenientStr(None)) }
            fn visit_i64<E: de::Error>(self, _: i64) -> Result<Self::Value, E> { Ok(LenientStr(None)) }
            fn visit_u64<E: de::Error>(self, _: u64) -> Result<Self::Value, E> { Ok(LenientStr(None)) }
            fn visit_f64<E: de::Error>(self, _: f64) -> Result<Self::Value, E> { Ok(LenientStr(None)) }
            fn visit_none<E: de::Error>(self) -> Result<Self::Value, E> { Ok(LenientStr(None)) }
            fn visit_unit<E: de::Error>(self) -> Result<Self::Value, E> { Ok(LenientStr(None)) }
            fn visit_seq<A: SeqAccess<'de>>(self, seq: A) -> Result<Self::Value, A::Error> {
                drain_seq(seq)?;
                Ok(LenientStr(None))
            }
            fn visit_map<A: MapAccess<'de>>(self, map: A) -> Result<Self::Value, A::Error> {
                drain_map(map)?;
                Ok(LenientStr(None))
            }
        }
        d.deserialize_any(V)
    }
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

fn parse_section(raw: Option<&RawValue>) -> Value {
    match raw.map(|rv| rv.get().trim()) {
        None | Some("[]" | "null") => Value::Null,
        Some(text) => serde_json::from_str(text).unwrap_or(Value::Null),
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
    {
        let providers = parse_section(saved.providers);
        pickers.load_providers(&providers);
    }
    {
        let config = parse_section(saved.config);
        pickers.load_config(&config);
        crate::plugin_host::services::app_meta::update_from_config(&config);
    }
    {
        let models = parse_section(saved.models);
        pickers.load_models(&models);
    }
    {
        let agents = parse_section(saved.agents);
        pickers.load_agents(&agents);
    }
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
            let mut v = json!({
                "id": m.id(),
                "providerID": m.provider(),
                "name": if m.latest() { format!("{} (latest)", m.name) } else { m.name.to_string() },
                "variants": m.variants.iter().map(|id| json!({ "id": id })).collect::<Vec<_>>(),
                // Whether its tokens cost money is all the header's usage asks of the cost, and
                // whether its input does all that makes one of OpenCode's models free.
                "cost": [{ "input": if paid(m) && !m.free() { 1.0 } else { 0.0 }, "output": if paid(m) { 1.0 } else { 0.0 } }],
            });
            if let Some(context) = catalog.limits.get(&m.key) {
                v["limit"] = json!({ "context": context });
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
