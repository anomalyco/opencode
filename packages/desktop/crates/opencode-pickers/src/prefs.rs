//! The model list's Favorites, Recent and what Manage models shows, as Desktop keeps them
//! (`providers/models.tsx` `ModelState`): lists of `{ providerID, modelID }`, newest first.
//! Recent holds the last five picks; `user` holds each model Manage models showed or hid. The
//! host keeps them (Desktop's `model` key); fixtures and tests keep them in memory.

use std::collections::hash_map::Entry;
use std::collections::{BTreeMap, HashMap};

use serde::ser::{SerializeMap, SerializeSeq, SerializeStruct};
use serde::{Serialize, Serializer};
use serde_json::Value;

const RECENT_LIMIT: usize = 5;
const INDEX_THRESHOLD: usize = 8;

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
    /// Provider groups folded shut in the model dialog and the preset menu: a provider's id, or the
    /// group's own (`Free`, `console`).
    collapsed: Vec<String>,
    write: Option<Write>,
}

fn keys(v: &Value) -> Vec<String> {
    v.as_array().into_iter().flatten()
        .filter_map(|m| Some([m["providerID"].as_str()?, ":", m["modelID"].as_str()?].concat()))
        .collect()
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
        let collapsed = v["collapsed"].as_array().into_iter().flatten().filter_map(|id| id.as_str().map(str::to_owned)).collect();
        ModelPrefs { favorites: keys(&v["favorite"]), recent, user, variants, speeds, collapsed, write }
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
        let mut iter = keys.into_iter();
        for _ in 0..INDEX_THRESHOLD {
            let Some(key) = iter.next() else {
                self.save();
                return;
            };
            self.set_visibility_one(key, shown);
        }
        if let Some(next) = iter.next() {
            self.set_visibility_indexed(next, &mut iter, shown);
        }
        self.save();
    }

    fn set_visibility_one(&mut self, key: &str, shown: bool) {
        match self.user.iter_mut().find(|(k, _)| k == key) {
            Some(entry) => entry.1 = shown,
            None => self.user.push((key.to_owned(), shown)),
        }
    }

    #[inline(never)]
    fn set_visibility_indexed<'a>(
        &mut self,
        first: &'a str,
        rest: &mut dyn Iterator<Item = &'a str>,
        shown: bool,
    ) {
        let (to_update, to_add) = {
            let cap = self.user.len().max(rest.size_hint().0.saturating_add(1).min(4096));
            let mut index: HashMap<&str, Option<usize>> = HashMap::with_capacity(cap);
            for (idx, (k, cur)) in self.user.iter().enumerate() {
                index.entry(k.as_str()).or_insert(if *cur == shown { None } else { Some(idx) });
            }
            let mut to_update = Vec::new();
            let mut to_add: Vec<&'a str> = Vec::new();
            for key in std::iter::once(first).chain(rest) {
                match index.entry(key) {
                    Entry::Occupied(mut e) => {
                        if let Some(idx) = e.get_mut().take() {
                            to_update.push(idx);
                        }
                    }
                    Entry::Vacant(e) => {
                        e.insert(None);
                        to_add.push(key);
                    }
                }
            }
            (to_update, to_add)
        };
        for idx in to_update {
            self.user[idx].1 = shown;
        }
        self.user.extend(to_add.into_iter().map(|key| (key.to_owned(), shown)));
    }

    /// Whether the provider group `id` is folded shut.
    pub fn is_collapsed(&self, id: &str) -> bool {
        self.collapsed.iter().any(|c| c == id)
    }

    /// Folds the provider group `id` shut, or opens it again.
    pub fn toggle_collapsed(&mut self, id: &str) {
        let before = self.collapsed.len();
        self.collapsed.retain(|c| c != id);
        if self.collapsed.len() == before {
            self.collapsed.push(id.to_owned());
        }
        self.save();
    }

    /// Stars or unstars a model; a new favourite goes first.
    pub fn toggle_favorite(&mut self, key: &str) {
        let before = self.favorites.len();
        self.favorites.retain(|k| k != key);
        if self.favorites.len() == before {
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
        let mut buf = Vec::with_capacity(estimated_json_bytes(self));
        if serde_json::to_writer(&mut buf, &PrefsWire(self)).is_err() {
            return;
        }
        let Ok(body) = String::from_utf8(buf) else { return };
        write(body);
    }

    pub(crate) fn estimated_bytes(&self) -> usize {
        let mut total = self
            .favorites
            .capacity()
            .saturating_mul(size_of::<String>())
            .saturating_add(self.recent.capacity().saturating_mul(size_of::<String>()))
            .saturating_add(self.collapsed.capacity().saturating_mul(size_of::<String>()))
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
        for s in &self.collapsed {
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

fn estimated_json_bytes(prefs: &ModelPrefs) -> usize {
    let mut total = 64usize;
    for k in &prefs.favorites {
        total = total.saturating_add(k.len()).saturating_add(30);
    }
    for k in &prefs.recent {
        total = total.saturating_add(k.len()).saturating_add(30);
    }
    for id in &prefs.collapsed {
        total = total.saturating_add(id.len()).saturating_add(3);
    }
    for (k, _) in &prefs.user {
        total = total.saturating_add(k.len()).saturating_add(50);
    }
    for (k, v) in &prefs.variants {
        total = total.saturating_add(k.len()).saturating_add(v.len()).saturating_add(6);
    }
    for (k, v) in &prefs.speeds {
        total = total.saturating_add(k.len()).saturating_add(v.len()).saturating_add(6);
    }
    total
}

struct ModelWire<'a> {
    provider: &'a str,
    model: &'a str,
}

impl Serialize for ModelWire<'_> {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let mut s = serializer.serialize_struct("ModelWire", 2)?;
        s.serialize_field("providerID", self.provider)?;
        s.serialize_field("modelID", self.model)?;
        s.end()
    }
}

struct RefListWire<'a>(&'a [String]);

impl Serialize for RefListWire<'_> {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let mut seq = serializer.serialize_seq(None)?;
        for key in self.0 {
            let Some((provider, model)) = key.split_once(':') else { continue };
            seq.serialize_element(&ModelWire { provider, model })?;
        }
        seq.end()
    }
}

struct UserWire<'a> {
    provider: &'a str,
    model: &'a str,
    visibility: &'static str,
}

impl Serialize for UserWire<'_> {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let mut s = serializer.serialize_struct("UserWire", 3)?;
        s.serialize_field("providerID", self.provider)?;
        s.serialize_field("modelID", self.model)?;
        s.serialize_field("visibility", self.visibility)?;
        s.end()
    }
}

struct UserListWire<'a>(&'a [(String, bool)]);

impl Serialize for UserListWire<'_> {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let mut seq = serializer.serialize_seq(None)?;
        for (key, shown) in self.0 {
            let Some((provider, model)) = key.split_once(':') else { continue };
            let visibility = if *shown { "show" } else { "hide" };
            seq.serialize_element(&UserWire { provider, model, visibility })?;
        }
        seq.end()
    }
}

fn has_slash_provider(entries: &BTreeMap<String, String>) -> bool {
    entries.keys().any(|k| k.split_once(':').is_some_and(|(p, _)| p.contains('/')))
}

#[cold]
#[inline(never)]
fn build_slash_map_dedup(entries: &BTreeMap<String, String>) -> serde_json::Map<String, Value> {
    entries
        .iter()
        .filter_map(|(k, v)| {
            let (p, m) = k.split_once(':')?;
            Some(([p, "/", m].concat(), Value::String(v.clone())))
        })
        .collect()
}

struct SlashMapWire<'a>(&'a BTreeMap<String, String>);

impl Serialize for SlashMapWire<'_> {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        if has_slash_provider(self.0) {
            // A provider id containing `/` can collide with another `provider:model` key after
            // replacing the first `:` with `/` (e.g. `a/b:c` vs `a:b/c`); fall back to
            // `serde_json::Map` to preserve insertion order and last-write-wins semantics.
            return build_slash_map_dedup(self.0).serialize(serializer);
        }
        let mut map = serializer.serialize_map(None)?;
        let mut key = String::new();
        for (k, v) in self.0 {
            let Some((p, m)) = k.split_once(':') else { continue };
            key.clear();
            key.reserve(k.len());
            key.push_str(p);
            key.push('/');
            key.push_str(m);
            map.serialize_entry(key.as_str(), v.as_str())?;
        }
        map.end()
    }
}

struct PrefsWire<'a>(&'a ModelPrefs);

impl Serialize for PrefsWire<'_> {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        // Destructure exhaustively so adding a field to `ModelPrefs` updates this serializer.
        let ModelPrefs { favorites, recent, user, variants, speeds, collapsed, write: _ } = self.0;
        let has_speed = speeds.keys().any(|k| k.contains(':'));
        let fields = 4 + usize::from(has_speed) + usize::from(!collapsed.is_empty());
        let mut s = serializer.serialize_struct("ModelPrefs", fields)?;
        s.serialize_field("favorite", &RefListWire(favorites))?;
        s.serialize_field("recent", &RefListWire(recent))?;
        s.serialize_field("user", &UserListWire(user))?;
        s.serialize_field("variant", &SlashMapWire(variants))?;
        if has_speed {
            s.serialize_field("speed", &SlashMapWire(speeds))?;
        }
        if !collapsed.is_empty() {
            s.serialize_field("collapsed", collapsed)?;
        }
        s.end()
    }
}
