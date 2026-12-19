//! The model list's Favorites, Recent and what Manage models shows, as Desktop keeps them
//! (`providers/models.tsx` `ModelState`): lists of `{ providerID, modelID }`, newest first.
//! Recent holds the last five picks; `user` holds each model Manage models showed or hid. The
//! host keeps them (Desktop's `model` key); fixtures and tests keep them in memory.

use std::collections::BTreeMap;

use serde_json::{Value, json};

const RECENT_LIMIT: usize = 5;

/// How a host keeps the prefs: their JSON body, after each change.
pub type Write = fn(String);

#[derive(Default)]
pub struct ModelPrefs {
    /// `provider:id` keys, newest first.
    pub favorites: Vec<String>,
    pub recent: Vec<String>,
    /// `provider:id` keys Manage models showed (true) or hid (false), in the order first set.
    pub user: Vec<(String, bool)>,
    /// The effort last chosen for each model, by `provider:id`: one of its efforts, or
    /// `default` for none (`ModelState.variant`, keyed `provider/model` there).
    variants: BTreeMap<String, String>,
    /// The speed last chosen for each model, by `provider:id` (`ModelState.speed`, keyed
    /// `provider/model` there; absent means standard speed).
    speeds: BTreeMap<String, String>,
    write: Option<Write>,
}

fn keys(v: &Value) -> Vec<String> {
    v.as_array().into_iter().flatten()
        .filter_map(|m| Some([m["providerID"].as_str()?, ":", m["modelID"].as_str()?].concat()))
        .collect()
}

fn refs(keys: &[String]) -> Vec<Value> {
    keys.iter().filter_map(|k| k.split_once(':')).map(|(p, m)| json!({ "providerID": p, "modelID": m })).collect()
}

impl ModelPrefs {
    /// The prefs saved as `v` (Desktop's `ModelState`); picks and stars are kept with `write`.
    pub fn from_json(v: &Value, write: Option<Write>) -> ModelPrefs {
        let mut recent = keys(&v["recent"]);
        recent.truncate(RECENT_LIMIT);
        let user = v["user"].as_array().into_iter().flatten()
            .filter_map(|m| Some(([m["providerID"].as_str()?, ":", m["modelID"].as_str()?].concat(), m["visibility"].as_str()? == "show")))
            .collect();
        let variants = v["variant"].as_object().into_iter().flatten()
            .filter_map(|(k, variant)| Some((k.split_once('/').map(|(p, m)| [p, ":", m].concat())?, variant.as_str()?.to_owned())))
            .collect();
        let speeds = v["speed"].as_object().into_iter().flatten()
            .filter_map(|(k, speed)| Some((k.split_once('/').map(|(p, m)| [p, ":", m].concat())?, speed.as_str()?.to_owned())))
            .collect();
        ModelPrefs { favorites: keys(&v["favorite"]), recent, user, variants, speeds, write }
    }

    pub fn is_favorite(&self, key: &str) -> bool {
        self.favorites.iter().any(|k| k == key)
    }

    /// Whether Manage models showed (`Some(true)`) or hid the model; none when it never did.
    pub fn visibility(&self, key: &str) -> Option<bool> {
        self.user.iter().find(|(k, _)| k == key).map(|(_, shown)| *shown)
    }

    /// Shows or hides models in the list, as Manage models' switches do.
    pub fn set_visibility<'a>(&mut self, keys: impl IntoIterator<Item = &'a str>, shown: bool) {
        for key in keys {
            match self.user.iter_mut().find(|(k, _)| k == key) {
                Some(entry) => entry.1 = shown,
                None => self.user.push((key.to_owned(), shown)),
            }
        }
        self.save();
    }

    /// Stars or unstars a model; a new favourite goes first.
    pub fn toggle_favorite(&mut self, key: &str) {
        if self.is_favorite(key) {
            self.favorites.retain(|k| k != key);
        } else {
            self.favorites.insert(0, key.to_owned());
        }
        self.save();
    }

    /// A pick: first in Recent, once.
    pub fn picked(&mut self, key: &str) {
        match self.recent.iter().position(|k| k == key) {
            // Already listed: move it first in place, with no allocation and one shift of its
            // prefix; a stored list that named it twice drops the later copies.
            Some(at) => {
                if self.recent[at + 1..].iter().any(|k| k == key) {
                    let mut seen = false;
                    self.recent.retain(|k| k != key || !std::mem::replace(&mut seen, true));
                }
                self.recent[..=at].rotate_right(1);
            }
            // New: drop what falls off the end first, so the insert shifts at most four keys.
            None => {
                self.recent.truncate(RECENT_LIMIT - 1);
                self.recent.insert(0, key.to_owned());
            }
        }
        self.recent.truncate(RECENT_LIMIT);
        self.save();
    }

    /// The effort saved under the model `key` itself: an effort's id, or `default`.
    pub fn variant(&self, key: &str) -> Option<&str> {
        self.variants.get(key).map(String::as_str)
    }

    /// Remembers the model `key`'s effort; "" is its default (`models.tsx` `setVariant`).
    pub fn set_variant(&mut self, key: &str, variant: &str) {
        let variant = if variant.is_empty() { "default" } else { variant };
        if let Some(cur) = self.variants.get_mut(key) {
            if cur == variant {
                return;
            }
            cur.clear();
            cur.push_str(variant);
        } else {
            self.variants.insert(key.to_owned(), variant.to_owned());
        }
        self.save();
    }

    /// The speed last chosen for the standard model `key`; `None` means standard speed.
    pub fn speed(&self, key: &str) -> Option<&str> {
        self.speeds.get(key).map(String::as_str)
    }

    /// Remembers the speed last chosen for standard model `key` (`models.tsx` `speed.remember`).
    pub fn set_speed(&mut self, key: &str, speed: Option<&str>) {
        match speed {
            Some(s) if !s.is_empty() => {
                if let Some(cur) = self.speeds.get_mut(key) {
                    if cur == s {
                        return;
                    }
                    cur.clear();
                    cur.push_str(s);
                } else {
                    self.speeds.insert(key.to_owned(), s.to_owned());
                }
            }
            _ => {
                if self.speeds.remove(key).is_none() {
                    return;
                }
            }
        }
        self.save();
    }

    /// Stars or unstars `standard_key`, removing any legacy speed-variant entries that map to it.
    pub fn toggle_favorite_standard(&mut self, standard_key: &str, normalize: impl Fn(&str) -> String) {
        // One pass and one `normalize` per key: whether any key maps to it is whether `retain`
        // dropped one.
        let before = self.favorites.len();
        self.favorites.retain(|k| normalize(k) != standard_key);
        let had = self.favorites.len() != before;
        if !had {
            self.favorites.insert(0, standard_key.to_owned());
        }
        self.save();
    }

    fn save(&self) {
        let Some(write) = self.write else { return };
        let user: Vec<Value> = self.user.iter().filter_map(|(k, shown)| {
            let (p, m) = k.split_once(':')?;
            Some(json!({ "providerID": p, "modelID": m, "visibility": if *shown { "show" } else { "hide" } }))
        }).collect();
        let variant: serde_json::Map<String, Value> = self.variants.iter()
            .filter_map(|(k, variant)| Some((k.split_once(':').map(|(p, m)| format!("{p}/{m}"))?, json!(variant))))
            .collect();
        let speed: serde_json::Map<String, Value> = self.speeds.iter()
            .filter_map(|(k, sp)| Some((k.split_once(':').map(|(p, m)| format!("{p}/{m}"))?, json!(sp))))
            .collect();
        let mut obj = json!({ "favorite": refs(&self.favorites), "recent": refs(&self.recent), "user": user, "variant": variant });
        if !speed.is_empty() {
            obj["speed"] = Value::Object(speed);
        }
        write(obj.to_string());
    }

    pub(crate) fn estimated_bytes(&self) -> usize {
        let mut total = self
            .favorites
            .capacity()
            .saturating_mul(size_of::<String>())
            .saturating_add(self.recent.capacity().saturating_mul(size_of::<String>()))
            .saturating_add(self.user.capacity().saturating_mul(size_of::<(String, bool)>()))
            .saturating_add(
                self.variants
                    .len()
                    .saturating_mul(size_of::<(String, String)>().saturating_mul(2)),
            )
            .saturating_add(
                self.speeds
                    .len()
                    .saturating_mul(size_of::<(String, String)>().saturating_mul(2)),
            );
        for s in &self.favorites {
            total = total.saturating_add(s.capacity());
        }
        for s in &self.recent {
            total = total.saturating_add(s.capacity());
        }
        for (k, _) in &self.user {
            total = total.saturating_add(k.capacity());
        }
        for (k, v) in &self.variants {
            total = total.saturating_add(k.capacity()).saturating_add(v.capacity());
        }
        for (k, v) in &self.speeds {
            total = total.saturating_add(k.capacity()).saturating_add(v.capacity());
        }
        total
    }
}
