//! Speed-variant lookup index construction for [`ParsedModels`].

use rustc_hash::FxHashMap;

use super::{ParsedModels, cmp_key_parts};

impl ParsedModels {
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
        let mut grouped: FxHashMap<Box<str>, Vec<u32>> = FxHashMap::default();
        for (idx, base_key) in hits {
            self.models[idx].set_is_speed(true);
            if let Ok(u) = u32::try_from(idx) {
                grouped.entry(base_key).or_default().push(u);
            }
        }
        self.speeds_by_base = grouped.into_iter().map(|(k, v)| (k, v.into_boxed_slice())).collect();
        self.speeds_by_base.shrink_to_fit();
    }
}
