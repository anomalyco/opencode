//! Persistent store for saved model presets (`packages/app/src/providers/models/preset-store.ts`,
//! `opencode#69456`), kept in Desktop's global `model.presets` key (`opencode.global.dat`).

use serde_json::{Value, json};

use super::Preset;
use crate::prefs::Write;

#[derive(Default)]
pub struct ModelPresetsStore {
    /// Absent until the first edit: until then presets follow starred favorites.
    saved: Option<Vec<Preset>>,
    write: Option<Write>,
}

impl ModelPresetsStore {
    pub fn from_json(v: &Value, write: Option<Write>) -> Self {
        let saved = v.get("items").and_then(Value::as_array).map(|arr| {
            arr.iter()
                .filter_map(|item| {
                    let provider_id = item["providerID"].as_str()?.to_owned();
                    let model_id = item["modelID"].as_str()?.to_owned();
                    let variant = item["variant"].as_str().filter(|s| !s.is_empty()).map(str::to_owned);
                    let speed = item["speed"].as_str().filter(|s| !s.is_empty()).map(str::to_owned);
                    Some(Preset { provider_id, model_id, variant, speed })
                })
                .collect()
        });
        Self { saved, write }
    }

    pub fn saved(&self) -> Option<&[Preset]> {
        self.saved.as_deref()
    }

    pub fn save(&mut self, presets: Vec<Preset>) {
        self.saved = Some(presets);
        self.persist();
    }

    fn persist(&self) {
        let Some(write) = self.write else { return };
        let mut obj = serde_json::Map::new();
        if let Some(items) = &self.saved {
            let list: Vec<Value> = items
                .iter()
                .map(|p| {
                    let mut m = serde_json::Map::new();
                    m.insert("providerID".into(), json!(p.provider_id));
                    m.insert("modelID".into(), json!(p.model_id));
                    if let Some(v) = &p.variant {
                        m.insert("variant".into(), json!(v));
                    }
                    if let Some(s) = &p.speed {
                        m.insert("speed".into(), json!(s));
                    }
                    Value::Object(m)
                })
                .collect();
            obj.insert("items".into(), Value::Array(list));
        }
        write(Value::Object(obj).to_string());
    }
}