//! Raw `/api/model` JSON accumulation into [`ParsedModels`]: context limits, input costs, paid
//! flags, speed variants, promotions, and families.

use std::cmp::Ordering;
use std::collections::HashMap;
use std::sync::Arc;

use opencode_kit::model::{ModelPromotion, ModelSpeed};
use serde_json::Value;

use super::{META_HAS_INPUT_COST, META_HAS_LIMIT, META_PAID, ModelMeta, ParsedModels, cmp_key_parts};

fn apply_meta_entry(entry: &mut ModelMeta, limit: Option<u64>, input_cost: Option<f64>, is_paid: bool) {
    if let Some(n) = limit {
        entry.context_limit = n;
        entry.flags |= META_HAS_LIMIT;
    }
    if let Some(c) = input_cost {
        entry.input_cost = c;
        entry.flags |= META_HAS_INPUT_COST;
    }
    if is_paid {
        entry.flags |= META_PAID;
    }
}

impl ParsedModels {
    /// Reads `experimental.speed`, `experimental.promotion`, and `family` from raw `/api/model`
    /// or fixture JSON, then flags each speed-variant model whose base exists in `self.models`.
    pub(super) fn accumulate_extras(&mut self, models: &Value) {
        let mut family_pool: HashMap<&str, Arc<str>> = HashMap::new();
        for m in models.as_array().into_iter().flatten() {
            let Some(id) = m["id"].as_str() else { continue };
            let provider = m["providerID"].as_str().or(m["provider"].as_str()).unwrap_or("");
            let sp = if m["experimental"]["speed"].is_object() { &m["experimental"]["speed"] } else { &m["speed"] };
            if let (Some(base), Some(sid)) = (
                sp["base"].as_str().filter(|s| !s.is_empty()),
                sp["id"].as_str().filter(|s| !s.is_empty()),
            ) {
                let key: Box<str> = format!("{provider}:{id}").into_boxed_str();
                self.speeds.insert(key, ModelSpeed {
                    base: base.to_owned(),
                    id: sid.to_owned(),
                    faster: sp["faster"].as_bool().unwrap_or(false),
                });
            }
            let pr = if m["experimental"]["promotion"].is_object() { &m["experimental"]["promotion"] } else { &m["promotion"] };
            if let (Some(factor), Some(until)) = (pr["factor"].as_f64(), pr["until"].as_str().filter(|s| !s.is_empty())) {
                let key: Box<str> = format!("{provider}:{id}").into_boxed_str();
                self.promotions.insert(key, ModelPromotion { factor, until: until.to_owned() });
            }
            if let Some(fam) = m["family"].as_str().filter(|s| !s.is_empty()) {
                let shared = family_pool.get(fam).cloned().unwrap_or_else(|| {
                    let s: Arc<str> = Arc::from(fam);
                    family_pool.insert(fam, Arc::clone(&s));
                    s
                });
                let key: Box<str> = format!("{provider}:{id}").into_boxed_str();
                self.families.insert(key, shared);
            }
        }
        self.speeds.shrink_to_fit();
        self.promotions.shrink_to_fit();
        self.families.shrink_to_fit();
        self.rebuild_speed_index();
    }

    pub(super) fn rebuild_speed_index(&mut self) {
        self.speeds_by_base.clear();
        for m in self.models.iter_mut() {
            m.set_is_speed(false);
        }
        if self.speeds.is_empty() {
            return;
        }
        let mut hits: Vec<(usize, Box<str>)> = Vec::new();
        for (idx, m) in self.models.iter().enumerate() {
            let Some(sp) = self.speeds.get(m.key.as_ref()) else { continue };
            let provider = m.provider();
            if self
                .by_key
                .binary_search_by(|&i| cmp_key_parts(&self.models[i as usize].key, provider, &sp.base))
                .is_ok()
            {
                hits.push((idx, format!("{provider}:{}", sp.base).into_boxed_str()));
            }
        }
        let mut grouped: HashMap<Box<str>, Vec<u32>> = HashMap::new();
        for (idx, base_key) in hits {
            self.models[idx].set_is_speed(true);
            if let Ok(u) = u32::try_from(idx) {
                grouped.entry(base_key).or_default().push(u);
            }
        }
        self.speeds_by_base = grouped.into_iter().map(|(k, v)| (k, v.into_boxed_slice())).collect();
        self.speeds_by_base.shrink_to_fit();
    }

    pub(super) fn accumulate_limits(&mut self, models: &Value) {
        let mut extra_updates: HashMap<Box<str>, ModelMeta> = HashMap::new();
        for m in models.as_array().into_iter().flatten() {
            let Some(id) = m["id"].as_str() else { continue };
            let provider = m["providerID"].as_str().or(m["provider"].as_str()).unwrap_or("");
            let limit = m["limit"]["context"].as_u64();
            // Desktop's `showCost`: any tier's input, output or cache costs something.
            let cost = &m["cost"];
            let costs = cost.as_array().map_or(std::slice::from_ref(cost), Vec::as_slice);
            let input = costs
                .iter()
                .find(|c| c.get("tier").is_none())
                .or(costs.first())
                .and_then(|c| c["input"].as_f64());
            let is_paid = costs.iter().any(|c| {
                [&c["input"], &c["output"], &c["cache"]["read"], &c["cache"]["write"]]
                    .iter()
                    .any(|v| v.as_f64().is_some_and(|x| x > 0.0))
            });
            if limit.is_none() && input.is_none() && !is_paid {
                continue;
            }
            if let Ok(pos) = self.by_key.binary_search_by(|&idx| cmp_key_parts(&self.models[idx as usize].key, provider, id)) {
                let mut start = pos;
                while start > 0 && cmp_key_parts(&self.models[self.by_key[start - 1] as usize].key, provider, id) == Ordering::Equal {
                    start -= 1;
                }
                let mut end = pos + 1;
                while end < self.by_key.len() && cmp_key_parts(&self.models[self.by_key[end] as usize].key, provider, id) == Ordering::Equal {
                    end += 1;
                }
                for &idx in &self.by_key[start..end] {
                    let i = idx as usize;
                    apply_meta_entry(&mut self.meta[i], limit, input, is_paid);
                    if is_paid {
                        self.models[i].set_paid(true);
                    }
                }
            } else if let Ok(ep) = self.extra_meta.binary_search_by(|(k, _)| cmp_key_parts(k, provider, id)) {
                apply_meta_entry(&mut self.extra_meta[ep].1, limit, input, is_paid);
            } else {
                let key = format!("{provider}:{id}").into_boxed_str();
                apply_meta_entry(extra_updates.entry(key).or_default(), limit, input, is_paid);
            }
        }
        if !extra_updates.is_empty() {
            let mut merged = Vec::with_capacity(self.extra_meta.len() + extra_updates.len());
            merged.extend(std::mem::take(&mut self.extra_meta).into_vec());
            merged.extend(extra_updates);
            merged.sort_unstable_by(|(a, _), (b, _)| a.as_ref().cmp(b.as_ref()));
            self.extra_meta = merged.into_boxed_slice();
        }
        self.recount_meta();
    }
}
