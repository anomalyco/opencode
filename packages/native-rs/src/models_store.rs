use std::collections::HashMap;
use std::fmt;
use std::ops::Range;

use serde::de::{MapAccess, Visitor};
use serde::{Deserialize, Deserializer, Serialize};
use serde_json::value::RawValue;

use crate::ffi::memory_trim;

const EMPTY_SLOT: u32 = u32::MAX;

#[derive(Clone, Copy)]
struct ModelSlot {
    provider_idx: u32,
    key_off: u32,
    key_len: u32,
    val_off: u32,
    val_len: u32,
}

#[derive(Clone)]
pub struct ProviderEntry {
    pub key: String,
    pub id: String,
    pub name: String,
    pub env: Vec<String>,
    pub model_range: Range<usize>,
}

/// Compact contiguous byte-arena & hash-indexed store for models.dev catalogs.
/// Keeps the multi-MB JSON catalog in ~10 MB of Rust memory instead of ~98 MB of JS objects,
/// serving single-model (`get_model`) and single-provider (`get_provider`) queries on demand.
pub struct ModelsStore {
    arena: Vec<u8>,
    key_arena: Vec<u8>,
    slots: Vec<ModelSlot>,
    hash_table: Vec<u32>,
    providers: Vec<ProviderEntry>,
    provider_lookup: HashMap<String, usize>,
    is_v1: bool,
}

#[derive(Serialize)]
pub struct ModelsStoreStats {
    pub providers: usize,
    pub models: usize,
    pub arena_bytes: usize,
    pub metadata_bytes: usize,
    pub is_v1: bool,
}

#[derive(Serialize)]
pub struct ProviderSummary {
    pub key: String,
    pub id: String,
    pub name: String,
    pub env: Vec<String>,
    pub model_count: usize,
}

pub enum OpenError {
    Io(String),
    Json(String),
}

#[inline]
fn hash_provider_model(provider_idx: u32, key: &[u8]) -> u64 {
    let mut h: u64 = 0xcbf29ce484222325 ^ (provider_idx as u64).wrapping_mul(0x9e3779b97f4a7c15);
    for &b in key {
        h ^= b as u64;
        h = h.wrapping_mul(0x100000001b3);
    }
    h
}

struct OrderedRawMap<'a>(Vec<(&'a str, &'a RawValue)>);

impl<'de: 'a, 'a> Deserialize<'de> for OrderedRawMap<'a> {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct MapVisitor;
        impl<'de> Visitor<'de> for MapVisitor {
            type Value = OrderedRawMap<'de>;
            fn expecting(&self, f: &mut fmt::Formatter) -> fmt::Result {
                f.write_str("JSON object")
            }
            fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Self::Value, A::Error> {
                let mut entries = Vec::with_capacity(map.size_hint().unwrap_or(16));
                while let Some((k, v)) = map.next_entry::<&'de str, &'de RawValue>()? {
                    entries.push((k, v));
                }
                Ok(OrderedRawMap(entries))
            }
        }
        deserializer.deserialize_map(MapVisitor)
    }
}

impl ModelsStore {
    pub fn open_file(path: &str) -> Result<Self, OpenError> {
        let bytes = std::fs::read(path).map_err(|e| OpenError::Io(e.to_string()))?;
        let store = Self::from_bytes(&bytes);
        drop(bytes);
        memory_trim();
        store
    }

    pub fn from_bytes(bytes: &[u8]) -> Result<Self, OpenError> {
        #[derive(Deserialize)]
        struct NpmCheck<'a> {
            #[serde(borrow, default)]
            npm: Option<&'a RawValue>,
        }

        #[derive(Deserialize)]
        struct RawProvider<'a> {
            #[serde(default)]
            id: Option<String>,
            #[serde(default)]
            name: Option<String>,
            #[serde(default)]
            env: Option<Vec<String>>,
            #[serde(borrow, default)]
            models: Option<OrderedRawMap<'a>>,
        }

        let top: OrderedRawMap<'_> =
            serde_json::from_slice(bytes).map_err(|e| OpenError::Json(e.to_string()))?;

        // v1 catalogs identify providers with a top-level string `npm` field.
        for (_, raw) in &top.0 {
            if let Ok(entry) = serde_json::from_str::<NpmCheck<'_>>(raw.get()) {
                if let Some(npm_raw) = entry.npm {
                    if npm_raw.get().starts_with('"') {
                        return Ok(Self {
                            arena: Vec::new(),
                            key_arena: Vec::new(),
                            slots: Vec::new(),
                            hash_table: Vec::new(),
                            providers: Vec::new(),
                            provider_lookup: HashMap::new(),
                            is_v1: true,
                        });
                    }
                }
            }
        }

        let mut arena = Vec::with_capacity(bytes.len());
        let mut key_arena = Vec::with_capacity(bytes.len() / 24);
        let mut slots = Vec::with_capacity(12_000);
        let mut providers = Vec::with_capacity(top.0.len());
        let mut provider_lookup = HashMap::with_capacity(top.0.len() * 2);

        for (prov_key, raw_prov) in top.0 {
            let Ok(parsed) = serde_json::from_str::<RawProvider<'_>>(raw_prov.get()) else {
                continue;
            };
            let (Some(id), Some(name), Some(env), Some(models)) =
                (parsed.id, parsed.name, parsed.env, parsed.models)
            else {
                continue;
            };
            let prov_idx = providers.len();
            let start = slots.len();

            for (model_key, raw_model) in models.0 {
                let model_json = raw_model.get().as_bytes();
                let val_off = u32::try_from(arena.len()).unwrap_or(u32::MAX);
                let val_len = u32::try_from(model_json.len()).unwrap_or(u32::MAX);
                arena.extend_from_slice(model_json);

                let key_bytes = model_key.as_bytes();
                let key_off = u32::try_from(key_arena.len()).unwrap_or(u32::MAX);
                let key_len = u32::try_from(key_bytes.len()).unwrap_or(u32::MAX);
                key_arena.extend_from_slice(key_bytes);

                slots.push(ModelSlot {
                    provider_idx: prov_idx as u32,
                    key_off,
                    key_len,
                    val_off,
                    val_len,
                });
            }

            let end = slots.len();
            provider_lookup.insert(prov_key.to_owned(), prov_idx);
            if prov_key != id && !provider_lookup.contains_key(&id) {
                provider_lookup.insert(id.clone(), prov_idx);
            }
            providers.push(ProviderEntry {
                key: prov_key.to_owned(),
                id,
                name,
                env,
                model_range: start..end,
            });
        }

        arena.shrink_to_fit();
        key_arena.shrink_to_fit();
        slots.shrink_to_fit();

        let cap = (slots.len() * 2).max(16).next_power_of_two();
        let mask = cap - 1;
        let mut hash_table = vec![EMPTY_SLOT; cap];
        for (slot_idx, slot) in slots.iter().enumerate() {
            let key_bytes = &key_arena[slot.key_off as usize..(slot.key_off + slot.key_len) as usize];
            let mut pos = (hash_provider_model(slot.provider_idx, key_bytes) as usize) & mask;
            while hash_table[pos] != EMPTY_SLOT {
                pos = (pos + 1) & mask;
            }
            hash_table[pos] = slot_idx as u32;
        }

        Ok(Self {
            arena,
            key_arena,
            slots,
            hash_table,
            providers,
            provider_lookup,
            is_v1: false,
        })
    }

    pub fn stats(&self) -> ModelsStoreStats {
        let metadata_bytes = self.key_arena.capacity()
            + self.slots.capacity() * std::mem::size_of::<ModelSlot>()
            + self.hash_table.capacity() * std::mem::size_of::<u32>()
            + self.providers.capacity() * std::mem::size_of::<ProviderEntry>();
        ModelsStoreStats {
            providers: self.providers.len(),
            models: self.slots.len(),
            arena_bytes: self.arena.capacity(),
            metadata_bytes,
            is_v1: self.is_v1,
        }
    }

    pub fn list_providers(&self) -> Vec<ProviderSummary> {
        self.providers
            .iter()
            .map(|p| ProviderSummary {
                key: p.key.clone(),
                id: p.id.clone(),
                name: p.name.clone(),
                env: p.env.clone(),
                model_count: p.model_range.len(),
            })
            .collect()
    }

    fn slot_key(&self, slot: &ModelSlot) -> &[u8] {
        &self.key_arena[slot.key_off as usize..(slot.key_off + slot.key_len) as usize]
    }

    fn slot_val(&self, slot: &ModelSlot) -> &[u8] {
        &self.arena[slot.val_off as usize..(slot.val_off + slot.val_len) as usize]
    }

    /// O(1) hash lookup for one `(provider_id, model_key)` pair, assembling JSON directly
    /// from the stored raw model slice without re-parsing JSON inside Rust.
    pub fn get_model_json(&self, provider_id: &str, model_key: &str) -> Option<Vec<u8>> {
        let &prov_idx = self.provider_lookup.get(provider_id)?;
        let prov = &self.providers[prov_idx];
        let mask = self.hash_table.len().checked_sub(1)?;
        let target_bytes = model_key.as_bytes();
        let mut pos = (hash_provider_model(prov_idx as u32, target_bytes) as usize) & mask;

        let mut matched_slot: Option<&ModelSlot> = None;
        loop {
            let entry = self.hash_table[pos];
            if entry == EMPTY_SLOT {
                break;
            }
            let slot = &self.slots[entry as usize];
            if slot.provider_idx == prov_idx as u32 && self.slot_key(slot) == target_bytes {
                matched_slot = Some(slot);
                break;
            }
            pos = (pos + 1) & mask;
        }

        let slot = matched_slot?;
        let raw_model = self.slot_val(slot);

        #[derive(Serialize)]
        struct ProviderHeader<'a> {
            id: &'a str,
            name: &'a str,
            env: &'a [String],
        }
        let header = serde_json::to_vec(&ProviderHeader {
            id: &prov.id,
            name: &prov.name,
            env: &prov.env,
        })
        .ok()?;

        let mut out = Vec::with_capacity(header.len() + raw_model.len() + 32);
        out.extend_from_slice(b"{\"provider\":");
        out.extend_from_slice(&header);
        out.extend_from_slice(b",\"model\":");
        out.extend_from_slice(raw_model);
        out.push(b'}');
        Some(out)
    }

    /// Returns JSON for a single provider with all of its raw model entries copied directly from the arena.
    pub fn get_provider_json(&self, provider_id: &str) -> Option<Vec<u8>> {
        let &prov_idx = self.provider_lookup.get(provider_id)?;
        let prov = &self.providers[prov_idx];

        let mut est = 128;
        for slot in &self.slots[prov.model_range.clone()] {
            est += slot.key_len as usize + slot.val_len as usize + 8;
        }
        let mut out = Vec::with_capacity(est);
        out.extend_from_slice(b"{\"id\":");
        out.extend_from_slice(&serde_json::to_vec(&prov.id).ok()?);
        out.extend_from_slice(b",\"name\":");
        out.extend_from_slice(&serde_json::to_vec(&prov.name).ok()?);
        out.extend_from_slice(b",\"env\":");
        out.extend_from_slice(&serde_json::to_vec(&prov.env).ok()?);
        out.extend_from_slice(b",\"models\":{");

        for (i, slot) in self.slots[prov.model_range.clone()].iter().enumerate() {
            if i > 0 {
                out.push(b',');
            }
            let key_str = std::str::from_utf8(self.slot_key(slot)).ok()?;
            out.extend_from_slice(&serde_json::to_vec(key_str).ok()?);
            out.push(b':');
            out.extend_from_slice(self.slot_val(slot));
        }
        out.extend_from_slice(b"}}");
        Some(out)
    }

    /// Returns minimal route hints (`id`, `type`, `recommended_api`, `api`) for a single provider,
    /// allowing TS to compute exact provider-wide `packageName` and `baseURL` without transferring full model specs.
    pub fn get_provider_routes_json(&self, provider_id: &str) -> Option<Vec<u8>> {
        #[derive(Deserialize)]
        struct ModelRoutePeek<'a> {
            id: Option<&'a str>,
            #[serde(rename = "type")]
            kind: Option<&'a str>,
            #[serde(borrow, default)]
            recommended_api: Option<&'a RawValue>,
            #[serde(borrow, default)]
            api: Option<&'a RawValue>,
        }

        let &prov_idx = self.provider_lookup.get(provider_id)?;
        let prov = &self.providers[prov_idx];
        let mut out = Vec::with_capacity(prov.model_range.len() * 192 + 128);
        out.extend_from_slice(b"{\"id\":");
        out.extend_from_slice(&serde_json::to_vec(&prov.id).ok()?);
        out.extend_from_slice(b",\"name\":");
        out.extend_from_slice(&serde_json::to_vec(&prov.name).ok()?);
        out.extend_from_slice(b",\"env\":");
        out.extend_from_slice(&serde_json::to_vec(&prov.env).ok()?);
        out.extend_from_slice(b",\"models\":[");

        for (i, slot) in self.slots[prov.model_range.clone()].iter().enumerate() {
            if i > 0 {
                out.push(b',');
            }
            let raw_bytes = self.slot_val(slot);
            let raw_str = std::str::from_utf8(raw_bytes).ok()?;
            let peek: ModelRoutePeek<'_> = serde_json::from_str(raw_str).unwrap_or(ModelRoutePeek {
                id: None,
                kind: None,
                recommended_api: None,
                api: None,
            });
            out.extend_from_slice(b"{\"id\":");
            out.extend_from_slice(&serde_json::to_vec(&peek.id).ok()?);
            out.extend_from_slice(b",\"type\":");
            out.extend_from_slice(&serde_json::to_vec(&peek.kind).ok()?);
            if let Some(rec) = peek.recommended_api {
                out.extend_from_slice(b",\"recommended_api\":");
                out.extend_from_slice(rec.get().as_bytes());
            }
            out.extend_from_slice(b",\"api\":");
            out.extend_from_slice(peek.api.map_or(b"{}", |v| v.get().as_bytes()));
            out.push(b'}');
        }
        out.extend_from_slice(b"]}");
        Some(out)
    }
}
