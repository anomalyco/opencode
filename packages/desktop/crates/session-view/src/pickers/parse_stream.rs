//! Unified single-pass `serde::Deserializer` parsers for `/api/provider`, `/api/model`,
//! `/api/agent`, and `/api/config` payloads, driving both zero-DOM `&str` inputs
//! (`Pickers::load_*_str`) and cached/fixture `&serde_json::Value` inputs through the same
//! visitors.

use std::collections::{HashMap, HashSet};
use std::fmt;
use std::sync::Arc;

use opencode_kit::json::lenient::{Atom, KeyStr, lenient_arms, map_visitor, seq_visitor};
use opencode_kit::model::{Model, ModelGroupName, ModelInputs, ModelPromotion, ModelRef, ModelSpeed};
use serde::de::{self, Deserializer, MapAccess, SeqAccess, Visitor};
use serde_json::Value;

use super::order;
use super::shared::{ParsedAgents, ParsedModels, ParsedProviders, StreamedMetaTarget, StreamedModelMeta};
use super::{Pickers, intern_group, normalized_variant, tight_string, wall_ms};

/// Zero-alloc strict ignorer using `deserialize_any` so overflowed numbers (e.g. `1e999`) are
/// rejected identically to `serde_json::Value`, unlike `serde::de::IgnoredAny`.
struct StrictIgnored;

fn strict_drain_seq<'de, A: SeqAccess<'de>>(mut seq: A) -> Result<(), A::Error> {
    while seq.next_element::<StrictIgnored>()?.is_some() {}
    Ok(())
}

fn strict_drain_map<'de, A: MapAccess<'de>>(mut map: A) -> Result<(), A::Error> {
    while map.next_entry::<KeyStr<'de>, StrictIgnored>()?.is_some() {}
    Ok(())
}

impl<'de> de::Deserialize<'de> for StrictIgnored {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        struct V;
        impl<'de> Visitor<'de> for V {
            lenient_arms!(StrictIgnored, StrictIgnored);
            fn visit_seq<A: SeqAccess<'de>>(self, seq: A) -> Result<Self::Value, A::Error> { strict_drain_seq(seq)?; Ok(StrictIgnored) }
            fn visit_map<A: MapAccess<'de>>(self, map: A) -> Result<Self::Value, A::Error> { strict_drain_map(map)?; Ok(StrictIgnored) }
        }
        d.deserialize_any(V)
    }
}

fn decode_str<'de, V: Visitor<'de>>(raw: &'de str, visitor: V, fallback: impl FnOnce() -> V::Value) -> V::Value {
    let mut de = serde_json::Deserializer::from_str(raw);
    match de.deserialize_any(visitor) {
        Ok(val) if de.end().is_ok() => val,
        _ => fallback(),
    }
}

fn decode_val<'de, V: Visitor<'de>>(val: &'de Value, visitor: V, fallback: impl FnOnce() -> V::Value) -> V::Value {
    val.deserialize_any(visitor).unwrap_or_else(|_| fallback())
}

fn decode_model_ref_map<'de, A: MapAccess<'de>>(map: &mut A, id_key: &str) -> Result<ModelRef, A::Error> {
    let (mut id, mut provider, mut variant) = (String::new(), String::new(), String::new());
    while let Some(k) = map.next_key::<KeyStr<'de>>()? {
        if &*k == id_key {
            id = map.next_value::<Atom<'de>>()?.into_string().unwrap_or_default();
        } else if &*k == "providerID" {
            provider = map.next_value::<Atom<'de>>()?.into_string().unwrap_or_default();
        } else if &*k == "variant" {
            variant = map.next_value::<Atom<'de>>()?.as_str().map_or("", normalized_variant).to_owned();
        } else {
            map.next_value::<StrictIgnored>()?;
        }
    }
    Ok(ModelRef { id, provider, variant })
}

macro_rules! map_fields {
    ($lt:lifetime, $name:ident, |$m:ident, $out:ident| { $($k:literal => $arm:expr),+ $(,)? }) => {
        map_visitor!($lt, $name, $name::default(), |$m| {
            let mut $out = $name::default();
            while let Some(k) = $m.next_key::<KeyStr<$lt>>()? {
                match &*k { $($k => $arm,)+ _ => { $m.next_value::<StrictIgnored>()?; } }
            }
            Ok($out)
        });
    };
}

impl Pickers {
    /// Streams `/api/provider` JSON directly from `&str` without building a `serde_json::Value` DOM.
    pub fn load_providers_str(&mut self, raw: &str) {
        self.install_uncached_providers(parse_providers_str(raw));
    }

    /// Streams `/api/model` JSON directly from `&str` without building a `serde_json::Value` DOM.
    pub fn load_models_str(&mut self, raw: &str) {
        let now = wall_ms();
        let cat = &mut *self.catalog;
        let p_cid = cat.cache.active_providers;
        let parsed = parse_models_stream(raw, &cat.providers, now, p_cid);
        cat.set_models_arc(Arc::new(parsed));
        cat.cache.active_models = 0;
        cat.cache.active_models_providers = p_cid;
    }

    /// Streams `/api/agent` JSON directly from `&str` without building a `serde_json::Value` DOM.
    pub fn load_agents_str(&mut self, raw: &str) {
        let (agents, agent_models) = parse_agents_str(raw);
        let cat = &mut *self.catalog;
        cat.set_agents_arc(Arc::new(ParsedAgents { agents, agent_models }));
        cat.cache.active_agents = 0;
    }

    /// Streams `/api/config` JSON directly from `&str` without building a `serde_json::Value` DOM.
    pub fn load_config_str(&mut self, raw: &str) {
        let configured = parse_config_str(raw);
        let cat = &mut *self.catalog;
        cat.configured = configured;
        cat.cache.active_config = 0;
    }
}

// ── `/api/provider` ──────────────────────────────────────────────────────────────────────────────

#[derive(Default)]
struct WireProvider { id: Option<String>, name: Option<String>, integration_id: Option<String>, package: Option<String> }
map_fields!('de, WireProvider, |map, out| {
    "id" => out.id = map.next_value::<Atom<'de>>()?.into_string(),
    "name" => out.name = map.next_value::<Atom<'de>>()?.into_string(),
    "integrationID" => out.integration_id = map.next_value::<Atom<'de>>()?.into_string(),
    "package" => out.package = map.next_value::<Atom<'de>>()?.into_string(),
});

struct ProvidersVisitor;
impl<'de> Visitor<'de> for ProvidersVisitor {
    lenient_arms!(ParsedProviders, ParsedProviders::default());
    fn visit_map<A: MapAccess<'de>>(self, map: A) -> Result<Self::Value, A::Error> {
        strict_drain_map(map)?;
        Ok(ParsedProviders::default())
    }
    fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<Self::Value, A::Error> {
        let (mut providers, mut provider_integrations) = (HashMap::new(), HashMap::new());
        let (mut native_providers, mut empty_package_providers) = (HashSet::new(), HashSet::new());
        let mut order = Vec::with_capacity(seq.size_hint().unwrap_or(0));
        while let Some(p) = seq.next_element::<WireProvider>()? {
            let Some(id) = p.id else { continue };
            if let Some(name) = p.name && !name.is_empty() && name != id { providers.insert(id.clone(), name); }
            if let Some(integration) = p.integration_id && !integration.is_empty() {
                provider_integrations.insert(id.clone(), integration);
            }
            match p.package.as_deref() {
                Some("") => { empty_package_providers.insert(id.clone()); }
                Some(_) => { native_providers.insert(id.clone()); }
                None => {}
            }
            order.push(id);
        }
        Ok(ParsedProviders {
            providers,
            provider_order: order.into_boxed_slice(),
            provider_integrations,
            native_providers,
            empty_package_providers,
        })
    }
}

fn parse_providers_str(raw: &str) -> ParsedProviders {
    decode_str(raw, ProvidersVisitor, ParsedProviders::default)
}

pub(super) fn parse_providers_value(providers: &Value) -> ParsedProviders {
    decode_val(providers, ProvidersVisitor, ParsedProviders::default)
}

// ── `/api/agent` ─────────────────────────────────────────────────────────────────────────────────

struct WireAgentModel(Option<ModelRef>);
map_visitor!('de, WireAgentModel, WireAgentModel(None), |map| {
    let model = decode_model_ref_map(&mut map, "id")?;
    Ok(WireAgentModel((!model.id.is_empty()).then_some(model)))
});

#[derive(Default)]
struct WireAgent { id: Option<String>, name: Option<String>, subagent: bool, hidden: bool, model: Option<ModelRef> }
map_fields!('de, WireAgent, |map, out| {
    "id" => out.id = map.next_value::<Atom<'de>>()?.into_string(),
    "name" => out.name = map.next_value::<Atom<'de>>()?.into_string(),
    "mode" => out.subagent = map.next_value::<Atom<'de>>()?.as_str() == Some("subagent"),
    "hidden" => out.hidden = map.next_value::<Atom<'de>>()?.as_bool().unwrap_or(false),
    "model" => out.model = map.next_value::<WireAgentModel>()?.0,
});

#[derive(Clone, Copy)]
enum AgentParseMode { Live, Fixture }

struct AgentsVisitor(AgentParseMode);
impl<'de> Visitor<'de> for AgentsVisitor {
    lenient_arms!((Box<[String]>, HashMap<String, ModelRef>), (Box::new([]), HashMap::new()));
    fn visit_map<A: MapAccess<'de>>(self, map: A) -> Result<Self::Value, A::Error> {
        strict_drain_map(map)?;
        Ok((Box::new([]), HashMap::new()))
    }
    fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<Self::Value, A::Error> {
        let mut list = Vec::with_capacity(seq.size_hint().unwrap_or(0));
        let mut agent_models = HashMap::new();
        match self.0 {
            AgentParseMode::Live => {
                while let Some(a) = seq.next_element::<WireAgent>()? {
                    if a.subagent || a.hidden { continue; }
                    let Some(id) = a.id.or(a.name) else { continue };
                    if let Some(model) = a.model { agent_models.insert(id.clone(), model); }
                    list.push(id);
                }
            }
            AgentParseMode::Fixture => {
                while let Some(atom) = seq.next_element::<Atom<'de>>()? {
                    if let Some(id) = atom.as_str() { list.push(tight_string(id)); }
                }
            }
        }
        Ok((list.into_boxed_slice(), agent_models))
    }
}

fn parse_agents_str(raw: &str) -> (Box<[String]>, HashMap<String, ModelRef>) {
    decode_str(raw, AgentsVisitor(AgentParseMode::Live), || (Box::new([]), HashMap::new()))
}

pub(super) fn parse_agents_value(agents: &Value) -> (Box<[String]>, HashMap<String, ModelRef>) {
    decode_val(agents, AgentsVisitor(AgentParseMode::Live), || (Box::new([]), HashMap::new()))
}

pub(super) fn parse_fixture_agents_value(agents: &Value) -> (Box<[String]>, HashMap<String, ModelRef>) {
    decode_val(agents, AgentsVisitor(AgentParseMode::Fixture), || (Box::new([]), HashMap::new()))
}

// ── `/api/config` ────────────────────────────────────────────────────────────────────────────────

#[derive(Default)]
enum WireConfigModel { #[default] Null, Present(Option<ModelRef>) }

impl<'de> de::Deserialize<'de> for WireConfigModel {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        struct V;
        impl<'de> Visitor<'de> for V {
            type Value = WireConfigModel;
            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result { f.write_str("any JSON value") }
            fn visit_unit<E: de::Error>(self) -> Result<Self::Value, E> { Ok(WireConfigModel::Null) }
            fn visit_none<E: de::Error>(self) -> Result<Self::Value, E> { Ok(WireConfigModel::Null) }
            fn visit_bool<E: de::Error>(self, _: bool) -> Result<Self::Value, E> { Ok(WireConfigModel::Present(Some(ModelRef::default()))) }
            fn visit_i64<E: de::Error>(self, _: i64) -> Result<Self::Value, E> { Ok(WireConfigModel::Present(Some(ModelRef::default()))) }
            fn visit_u64<E: de::Error>(self, _: u64) -> Result<Self::Value, E> { Ok(WireConfigModel::Present(Some(ModelRef::default()))) }
            fn visit_f64<E: de::Error>(self, _: f64) -> Result<Self::Value, E> { Ok(WireConfigModel::Present(Some(ModelRef::default()))) }
            fn visit_str<E: de::Error>(self, s: &str) -> Result<Self::Value, E> {
                Ok(WireConfigModel::Present(s.split_once('/').map(|(p, id)| ModelRef {
                    id: id.to_owned(), provider: p.to_owned(), variant: String::new(),
                })))
            }
            fn visit_seq<A: SeqAccess<'de>>(self, seq: A) -> Result<Self::Value, A::Error> {
                strict_drain_seq(seq)?;
                Ok(WireConfigModel::Present(Some(ModelRef::default())))
            }
            fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Self::Value, A::Error> {
                Ok(WireConfigModel::Present(Some(decode_model_ref_map(&mut map, "model")?)))
            }
        }
        d.deserialize_any(V)
    }
}

#[derive(Default)]
struct WireConfigInfo(WireConfigModel);
map_fields!('de, WireConfigInfo, |map, out| { "model" => out.0 = map.next_value::<WireConfigModel>()? });

#[derive(Default)]
struct WireConfigEntry { is_document: bool, info: WireConfigModel }
map_fields!('de, WireConfigEntry, |map, out| {
    "type" => out.is_document = map.next_value::<Atom<'de>>()?.as_str() == Some("document"),
    "info" => out.info = map.next_value::<WireConfigInfo>()?.0,
});

fn decode_config_seq<'de, A: SeqAccess<'de>>(seq: &mut A) -> Result<Option<ModelRef>, A::Error> {
    let mut last = None;
    while let Some(e) = seq.next_element::<WireConfigEntry>()? {
        if e.is_document && let WireConfigModel::Present(m) = e.info { last = m; }
    }
    Ok(last)
}

struct WireConfigSeq(Option<ModelRef>);
seq_visitor!('de, WireConfigSeq, WireConfigSeq(None), |seq| { Ok(WireConfigSeq(decode_config_seq(&mut seq)?)) });

struct ConfigVisitor;
impl<'de> Visitor<'de> for ConfigVisitor {
    lenient_arms!(Option<ModelRef>, None);
    fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<Self::Value, A::Error> { decode_config_seq(&mut seq) }
    fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Self::Value, A::Error> {
        let mut last = None;
        while let Some(k) = map.next_key::<KeyStr<'de>>()? {
            if &*k == "data" { last = map.next_value::<WireConfigSeq>()?.0; } else { map.next_value::<StrictIgnored>()?; }
        }
        Ok(last)
    }
}

fn parse_config_str(raw: &str) -> Option<ModelRef> {
    decode_str(raw, ConfigVisitor, || None)
}

pub(super) fn parse_config_value(config: &Value) -> Option<ModelRef> {
    decode_val(config, ConfigVisitor, || None)
}

// ── `/api/model` ─────────────────────────────────────────────────────────────────────────────────

#[derive(Default)]
struct WireVariantSettings(Option<String>);
map_fields!('de, WireVariantSettings, |map, out| {
    "acpModelID" => out.0 = map.next_value::<Atom<'de>>()?.into_string().filter(|s| !s.is_empty()),
});

struct WireVariantSeed(bool);

impl<'de> de::DeserializeSeed<'de> for WireVariantSeed {
    type Value = Option<(String, Option<String>)>;
    fn deserialize<D: Deserializer<'de>>(self, d: D) -> Result<Self::Value, D::Error> {
        struct V(bool);
        impl<'de> Visitor<'de> for V {
            type Value = Option<(String, Option<String>)>;
            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result { f.write_str("any JSON value") }
            fn visit_unit<E: de::Error>(self) -> Result<Self::Value, E> { Ok(None) }
            fn visit_none<E: de::Error>(self) -> Result<Self::Value, E> { Ok(None) }
            fn visit_bool<E: de::Error>(self, _: bool) -> Result<Self::Value, E> { Ok(None) }
            fn visit_i64<E: de::Error>(self, _: i64) -> Result<Self::Value, E> { Ok(None) }
            fn visit_u64<E: de::Error>(self, _: u64) -> Result<Self::Value, E> { Ok(None) }
            fn visit_f64<E: de::Error>(self, _: f64) -> Result<Self::Value, E> { Ok(None) }
            fn visit_str<E: de::Error>(self, v: &str) -> Result<Self::Value, E> { Ok(Some((tight_string(v), None))) }
            fn visit_string<E: de::Error>(self, mut v: String) -> Result<Self::Value, E> { v.shrink_to_fit(); Ok(Some((v, None))) }
            fn visit_seq<A: SeqAccess<'de>>(self, seq: A) -> Result<Self::Value, A::Error> { strict_drain_seq(seq)?; Ok(None) }
            fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Self::Value, A::Error> {
                if self.0 {
                    strict_drain_map(map)?;
                    return Ok(None);
                }
                let (mut id, mut acp_model_id) = (None, None);
                while let Some(k) = map.next_key::<KeyStr<'de>>()? {
                    match &*k {
                        "id" => id = map.next_value::<Atom<'de>>()?.as_str().map(tight_string),
                        "settings" => acp_model_id = map.next_value::<WireVariantSettings>()?.0,
                        _ => { map.next_value::<StrictIgnored>()?; }
                    }
                }
                Ok(id.map(|id| (id, acp_model_id)))
            }
        }
        d.deserialize_any(V(self.0))
    }
}

struct WireVariantsSeed(bool);

impl<'de> de::DeserializeSeed<'de> for WireVariantsSeed {
    type Value = (Vec<String>, Vec<(String, String)>);
    fn deserialize<D: Deserializer<'de>>(self, d: D) -> Result<Self::Value, D::Error> {
        struct V(bool);
        impl<'de> Visitor<'de> for V {
            lenient_arms!((Vec<String>, Vec<(String, String)>), (Vec::new(), Vec::new()));
            fn visit_map<A: MapAccess<'de>>(self, map: A) -> Result<Self::Value, A::Error> {
                strict_drain_map(map)?;
                Ok((Vec::new(), Vec::new()))
            }
            fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<Self::Value, A::Error> {
                let mut out = Vec::with_capacity(seq.size_hint().unwrap_or(0));
                let mut aliases = Vec::new();
                while let Some(v) = seq.next_element_seed(WireVariantSeed(self.0))? {
                    if let Some((id, acp_id)) = v {
                        if let Some(alias) = acp_id { aliases.push((alias, id.clone())); }
                        out.push(id);
                    }
                }
                Ok((out, aliases))
            }
        }
        d.deserialize_any(V(self.0))
    }
}

#[derive(Default)]
struct WireTime(Option<f64>);
map_fields!('de, WireTime, |map, out| { "released" => out.0 = map.next_value::<Atom<'de>>()?.as_f64() });

#[derive(Default)]
struct WireLimit(Option<u64>);
map_fields!('de, WireLimit, |map, out| { "context" => out.0 = map.next_value::<Atom<'de>>()?.as_u64() });

struct WireModelInputs(ModelInputs);
impl<'de> de::Deserialize<'de> for WireModelInputs {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        struct V;
        impl<'de> Visitor<'de> for V {
            lenient_arms!(WireModelInputs, WireModelInputs(ModelInputs::EMPTY));
            fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<Self::Value, A::Error> {
                let mut inputs = ModelInputs::EMPTY;
                while let Some(atom) = seq.next_element::<Atom<'de>>()? {
                    if let Some(kind) = atom.as_str() { inputs.insert(kind); }
                }
                Ok(WireModelInputs(inputs))
            }
            fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Self::Value, A::Error> {
                let mut inputs = ModelInputs::EMPTY;
                while let Some(k) = map.next_key::<KeyStr<'de>>()? {
                    inputs.set(&k, map.next_value::<Atom<'de>>()?.as_bool().unwrap_or(false));
                }
                Ok(WireModelInputs(inputs))
            }
        }
        d.deserialize_any(V)
    }
}

#[derive(Default)]
struct WireCapabilities { inputs: ModelInputs, tools: bool }
map_fields!('de, WireCapabilities, |map, out| {
    "input" => out.inputs = map.next_value::<WireModelInputs>()?.0,
    "tools" => out.tools = map.next_value::<Atom<'de>>()?.as_bool().unwrap_or(false),
});

#[derive(Default)]
struct WireCostCache { read: Option<f64>, write: Option<f64> }
map_fields!('de, WireCostCache, |map, out| {
    "read" => out.read = map.next_value::<Atom<'de>>()?.as_f64(),
    "write" => out.write = map.next_value::<Atom<'de>>()?.as_f64(),
});

#[derive(Default)]
struct WireCostEntry { has_tier: bool, input: Option<f64>, paid: bool }

fn decode_cost_map<'de, A: MapAccess<'de>>(map: &mut A) -> Result<WireCostEntry, A::Error> {
    let (mut has_tier, mut input, mut output, mut cache) = (false, None, None, WireCostCache::default());
    while let Some(k) = map.next_key::<KeyStr<'de>>()? {
        match &*k {
            "tier" => { has_tier = true; map.next_value::<StrictIgnored>()?; }
            "input" => input = map.next_value::<Atom<'de>>()?.as_f64(),
            "output" => output = map.next_value::<Atom<'de>>()?.as_f64(),
            "cache" => cache = map.next_value::<WireCostCache>()?,
            _ => { map.next_value::<StrictIgnored>()?; }
        }
    }
    let paid = [input, output, cache.read, cache.write].into_iter().any(|v| v.is_some_and(|x| x > 0.0));
    Ok(WireCostEntry { has_tier, input, paid })
}

map_visitor!('de, WireCostEntry, WireCostEntry::default(), |map| { decode_cost_map(&mut map) });

#[derive(Clone, Copy)]
struct WireCost { array_input_free: bool, input: Option<f64>, paid: bool }
impl Default for WireCost {
    fn default() -> Self { Self { array_input_free: true, input: None, paid: false } }
}

impl<'de> de::Deserialize<'de> for WireCost {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        struct V;
        impl<'de> Visitor<'de> for V {
            lenient_arms!(WireCost, WireCost::default());
            fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Self::Value, A::Error> {
                let entry = decode_cost_map(&mut map)?;
                Ok(WireCost { array_input_free: true, input: entry.input, paid: entry.paid })
            }
            fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<Self::Value, A::Error> {
                let (mut has_first, mut first_input) = (false, None);
                let (mut found_untiered, mut untiered_input, mut paid) = (false, None, false);
                while let Some(entry) = seq.next_element::<WireCostEntry>()? {
                    if !has_first { has_first = true; first_input = entry.input; }
                    if !found_untiered && !entry.has_tier { found_untiered = true; untiered_input = entry.input; }
                    paid |= entry.paid;
                }
                let input = if found_untiered { untiered_input } else { first_input };
                Ok(WireCost { array_input_free: !has_first || input == Some(0.0), input, paid })
            }
        }
        d.deserialize_any(V)
    }
}

struct WireSpeedObj(Option<Option<ModelSpeed>>);
map_visitor!('de, WireSpeedObj, WireSpeedObj(None), |map| {
    let (mut base, mut id, mut faster) = (None, None, false);
    while let Some(k) = map.next_key::<KeyStr<'de>>()? {
        match &*k {
            "base" => base = map.next_value::<Atom<'de>>()?.into_string().filter(|s| !s.is_empty()),
            "id" => id = map.next_value::<Atom<'de>>()?.into_string().filter(|s| !s.is_empty()),
            "faster" => faster = map.next_value::<Atom<'de>>()?.as_bool().unwrap_or(false),
            _ => { map.next_value::<StrictIgnored>()?; }
        }
    }
    Ok(WireSpeedObj(Some(base.zip(id).map(|(base, id)| ModelSpeed { base, id, faster }))))
});

struct WirePromotionObj(Option<Option<ModelPromotion>>);
map_visitor!('de, WirePromotionObj, WirePromotionObj(None), |map| {
    let (mut factor, mut until) = (None, None);
    while let Some(k) = map.next_key::<KeyStr<'de>>()? {
        match &*k {
            "factor" => factor = map.next_value::<Atom<'de>>()?.as_f64(),
            "until" => until = map.next_value::<Atom<'de>>()?.into_string().filter(|s| !s.is_empty()),
            _ => { map.next_value::<StrictIgnored>()?; }
        }
    }
    Ok(WirePromotionObj(Some(factor.zip(until).map(|(factor, until)| ModelPromotion { factor, until }))))
});

#[derive(Default)]
struct WireExperimental { speed: Option<Option<ModelSpeed>>, promotion: Option<Option<ModelPromotion>> }
map_fields!('de, WireExperimental, |map, out| {
    "speed" => out.speed = map.next_value::<WireSpeedObj>()?.0,
    "promotion" => out.promotion = map.next_value::<WirePromotionObj>()?.0,
});

#[derive(Default)]
struct WireModel {
    id: Option<String>,
    provider_id: Option<String>,
    provider_fallback: Option<String>,
    group: Option<String>,
    name: Option<String>,
    disabled: bool,
    deprecated: bool,
    variants: Vec<String>,
    acp_aliases: Vec<(String, String)>,
    released: Option<f64>,
    capabilities: WireCapabilities,
    package: Option<String>,
    cost: WireCost,
    context_limit: Option<u64>,
    exp_speed: Option<Option<ModelSpeed>>,
    top_speed: Option<Option<ModelSpeed>>,
    exp_promotion: Option<Option<ModelPromotion>>,
    top_promotion: Option<Option<ModelPromotion>>,
    family: Option<String>,
}

struct WireModelSeed(bool);

impl<'de> de::DeserializeSeed<'de> for WireModelSeed {
    type Value = WireModel;
    fn deserialize<D: Deserializer<'de>>(self, d: D) -> Result<Self::Value, D::Error> {
        struct V(bool);
        impl<'de> Visitor<'de> for V {
            lenient_arms!(WireModel, WireModel::default());
            fn visit_seq<A: SeqAccess<'de>>(self, seq: A) -> Result<Self::Value, A::Error> {
                strict_drain_seq(seq)?;
                Ok(WireModel::default())
            }
            fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Self::Value, A::Error> {
                let mut m = WireModel::default();
                while let Some(k) = map.next_key::<KeyStr<'de>>()? {
                    match &*k {
                        "id" => m.id = map.next_value::<Atom<'de>>()?.into_string(),
                        "providerID" => m.provider_id = map.next_value::<Atom<'de>>()?.into_string(),
                        "provider" => m.provider_fallback = map.next_value::<Atom<'de>>()?.into_string(),
                        "group" if self.0 => m.group = map.next_value::<Atom<'de>>()?.into_string(),
                        "name" => m.name = map.next_value::<Atom<'de>>()?.into_string(),
                        "enabled" => m.disabled = map.next_value::<Atom<'de>>()?.as_bool() == Some(false),
                        "status" => m.deprecated = map.next_value::<Atom<'de>>()?.as_str() == Some("deprecated"),
                        "variants" => {
                            let (variants, aliases) = map.next_value_seed(WireVariantsSeed(self.0))?;
                            m.variants = variants;
                            m.acp_aliases = aliases;
                        }
                        "time" => m.released = map.next_value::<WireTime>()?.0,
                        "capabilities" => m.capabilities = map.next_value::<WireCapabilities>()?,
                        "package" => m.package = map.next_value::<Atom<'de>>()?.into_string(),
                        "cost" => m.cost = map.next_value::<WireCost>()?,
                        "limit" => m.context_limit = map.next_value::<WireLimit>()?.0,
                        "experimental" => {
                            let exp = map.next_value::<WireExperimental>()?;
                            m.exp_speed = exp.speed;
                            m.exp_promotion = exp.promotion;
                        }
                        "speed" => m.top_speed = map.next_value::<WireSpeedObj>()?.0,
                        "promotion" => m.top_promotion = map.next_value::<WirePromotionObj>()?.0,
                        "family" => m.family = map.next_value::<Atom<'de>>()?.into_string().filter(|s| !s.is_empty()),
                        _ => { map.next_value::<StrictIgnored>()?; }
                    }
                }
                Ok(m)
            }
        }
        d.deserialize_any(V(self.0))
    }
}

struct ListedAux { released: Option<f64>, family: Option<Arc<str>>, speed_base_id: Option<(String, String)> }

/// Desktop's default model list (`models.tsx:128-140` `visible`): each provider's newest model
/// per `(family, free, speed_tier)` released in the last six months, OpenCode's free models, and
/// models with no release date (`time.released == 0`, `global-sync/utils.ts:122`). Speed variants
/// folded onto an existing base via `experimental.speed` are skipped so they never evict their
/// base model. Manage models controls explicit visibility; an explicit picker search also
/// discovers default-collapsed models matching the query by name or ID.
fn compute_hidden(models: &[Model], aux: &[ListedAux], now_ms: i64) -> Vec<bool> {
    const SIX_MONTHS: f64 = 6.0 * 30.436875 * 24.0 * 3600.0 * 1000.0;
    let present: HashSet<(&str, &str)> = models.iter().map(|m| (m.provider(), m.id())).collect();
    let mut shown: HashSet<&str> = HashSet::new();
    let mut newest: HashMap<(&str, &str, bool, &str), (i64, &str)> = HashMap::new();
    for (m, meta) in models.iter().zip(aux.iter()) {
        let (provider, id) = (m.provider(), m.id());
        if meta.speed_base_id.as_ref().is_some_and(|(base, _)| base != id && present.contains(&(provider, base.as_str()))) {
            continue;
        }
        let key = m.key.as_ref();
        let Some(released) = meta.released else { shown.insert(key); continue; };
        let free = m.free();
        if free { shown.insert(key); }
        if (now_ms as f64 - released).abs() >= SIX_MONTHS { continue; }
        let tier = meta.speed_base_id.as_ref().map_or_else(|| order::speed_tier_of_id(id), |(_, sid)| sid.as_str());
        let bucket = (provider, meta.family.as_deref().unwrap_or(""), free, tier);
        // A tie keeps the first listed.
        if newest.get(&bucket).is_none_or(|(t, _)| released as i64 > *t) {
            newest.insert(bucket, (released as i64, key));
        }
    }
    shown.extend(newest.into_values().map(|(_, k)| k));
    models.iter().map(|m| !shown.contains(m.key.as_ref())).collect()
}

enum ModelParseMode<'a> {
    Live { names: &'a HashMap<String, String>, now: i64 },
    Fixture,
}

struct ModelsVisitor<'a> { mode: ModelParseMode<'a>, providers_cid: u64 }

impl<'de> Visitor<'de> for ModelsVisitor<'_> {
    lenient_arms!(Option<ParsedModels>, None);

    fn visit_map<A: MapAccess<'de>>(self, map: A) -> Result<Self::Value, A::Error> {
        strict_drain_map(map)?;
        Ok(None)
    }

    fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<Self::Value, A::Error> {
        let fixture = matches!(self.mode, ModelParseMode::Fixture);
        let cap = seq.size_hint().unwrap_or(0);
        let mut models = Vec::with_capacity(cap);
        let mut listed_aux = Vec::with_capacity(if fixture { 0 } else { cap });
        let (mut meta_updates, mut variant_pool) = (Vec::new(), Vec::new());
        let (mut speeds, mut promotions, mut families, mut acp_aliases) = (HashMap::new(), HashMap::new(), HashMap::new(), HashMap::new());
        let mut family_pool: HashSet<Arc<str>> = HashSet::new();
        let mut groups: HashMap<String, ModelGroupName> = match self.mode {
            ModelParseMode::Live { names, .. } => HashMap::with_capacity(names.len().max(8)),
            ModelParseMode::Fixture => HashMap::new(),
        };

        while let Some(entry) = seq.next_element_seed(WireModelSeed(fixture))? {
            let speed = entry.exp_speed.or(entry.top_speed).flatten();
            let promotion = entry.exp_promotion.or(entry.top_promotion).flatten();
            let family_arc = entry.family.as_deref().map(|fam| {
                family_pool.get(fam).cloned().unwrap_or_else(|| {
                    let shared: Arc<str> = Arc::from(fam);
                    family_pool.insert(Arc::clone(&shared));
                    shared
                })
            });

            let listed_idx = match self.mode {
                ModelParseMode::Live { names, .. } => {
                    if !entry.disabled && !entry.deprecated {
                        let id = entry.id.as_deref().unwrap_or("");
                        let provider = entry.provider_id.as_deref().unwrap_or("");
                        let raw_name = entry.name.as_deref().unwrap_or("");
                        let latest = raw_name.contains("(latest)");
                        let name: Box<str> = if latest { raw_name.replace("(latest)", "").trim().into() } else { raw_name.trim().into() };
                        let group = intern_group(&mut groups, names.get(provider).map_or(provider, String::as_str));
                        let variants = Model::intern_variants(&mut variant_pool, entry.variants);
                        let has_package = entry.package.as_deref().is_some_and(|p| !p.is_empty());
                        let empty_package = entry.package.as_deref() == Some("");
                        // Retain raw `settings.acpModelID` aliases regardless of current provider
                        // state so late-arriving `/api/provider` updates take effect at query time.
                        if !has_package {
                            for (alias_id, variant_id) in entry.acp_aliases {
                                if alias_id != id {
                                    acp_aliases
                                        .entry(format!("{provider}:{alias_id}").into_boxed_str())
                                        .or_insert_with(|| (Box::from(id), variant_id.into_boxed_str()));
                                }
                            }
                        }
                        let model = Model::new(provider, id, group, name)
                            .with_variants(variants)
                            .with_free(provider == "opencode" && entry.cost.array_input_free)
                            .with_latest(latest)
                            .with_released(entry.released.map_or(0, |r| r as i64))
                            .with_inputs(entry.capabilities.inputs)
                            .with_audio_package(entry.package.as_deref())
                            .with_has_package(has_package)
                            .with_empty_package(empty_package)
                            .with_tools(entry.capabilities.tools);
                        let idx = models.len();
                        models.push(model);
                        listed_aux.push(ListedAux {
                            released: entry.released.filter(|&r| r != 0.0),
                            family: family_arc.clone(),
                            speed_base_id: speed.as_ref().map(|sp| (sp.base.clone(), sp.id.clone())),
                        });
                        Some(idx)
                    } else {
                        None
                    }
                }
                ModelParseMode::Fixture => {
                    let id = entry.id.as_deref().unwrap_or("");
                    let provider = entry.provider_fallback.as_deref().or(entry.provider_id.as_deref()).unwrap_or("");
                    let group = intern_group(&mut groups, entry.group.as_deref().unwrap_or(""));
                    let variants = Model::intern_variants(&mut variant_pool, entry.variants);
                    let model = Model::new(provider, id, group, entry.name.as_deref().unwrap_or(""))
                        .with_variants(variants)
                        .with_released(entry.released.map_or(0, |r| r as i64))
                        .with_inputs(entry.capabilities.inputs)
                        .with_audio_package(entry.package.as_deref())
                        .with_has_package(entry.package.as_deref().is_some_and(|p| !p.is_empty()))
                        .with_empty_package(entry.package.as_deref() == Some(""))
                        .with_tools(entry.capabilities.tools);
                    let idx = models.len();
                    models.push(model);
                    Some(idx)
                }
            };

            if let Some(id) = entry.id.as_deref() {
                let meta_provider = entry.provider_id.as_deref().or(entry.provider_fallback.as_deref()).unwrap_or("");
                if entry.context_limit.is_some() || entry.cost.input.is_some() || entry.cost.paid {
                    let target = match listed_idx {
                        Some(idx) if models[idx].provider() == meta_provider => StreamedMetaTarget::Listed(idx),
                        _ => StreamedMetaTarget::Extra(format!("{meta_provider}:{id}").into_boxed_str()),
                    };
                    meta_updates.push(StreamedModelMeta { target, limit: entry.context_limit, input_cost: entry.cost.input, is_paid: entry.cost.paid });
                }
                if speed.is_some() || promotion.is_some() || family_arc.is_some() {
                    let key: Box<str> = format!("{meta_provider}:{id}").into_boxed_str();
                    if let Some(sp) = speed { speeds.insert(key.clone(), sp); }
                    if let Some(pr) = promotion { promotions.insert(key.clone(), pr); }
                    if let Some(fam) = family_arc { families.insert(key, fam); }
                }
            }
        }

        if let ModelParseMode::Live { now, .. } = self.mode {
            let hidden_flags = compute_hidden(&models, &listed_aux, now);
            for (m, hidden) in models.iter_mut().zip(hidden_flags) { m.set_hidden(hidden); }
        }
        Ok(Some(ParsedModels::from_streamed(models, meta_updates, speeds, promotions, families, acp_aliases, self.providers_cid)))
    }
}

fn parse_models_stream(
    raw: &str,
    names: &HashMap<String, String>,
    now: i64,
    providers_cid: u64,
) -> ParsedModels {
    decode_str(raw, ModelsVisitor { mode: ModelParseMode::Live { names, now }, providers_cid }, || None)
        .unwrap_or_else(|| ParsedModels::from_models(Vec::new(), providers_cid))
}

pub(super) fn parse_models_value(
    models: &Value,
    names: &HashMap<String, String>,
    now: i64,
    providers_cid: u64,
) -> ParsedModels {
    decode_val(models, ModelsVisitor { mode: ModelParseMode::Live { names, now }, providers_cid }, || None)
        .unwrap_or_else(|| ParsedModels::from_models(Vec::new(), providers_cid))
}

pub(super) fn parse_fixture_models_value(models: &Value) -> ParsedModels {
    decode_val(models, ModelsVisitor { mode: ModelParseMode::Fixture, providers_cid: 0 }, || None)
        .unwrap_or_else(|| ParsedModels::from_models(Vec::new(), 0))
}
