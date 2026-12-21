//! A plugin's message catalogs (`locales/<lang>.json`), by language. A built-in's are the table
//! `build.rs` made of them (`catalog_table`), read where it lies in the binary: starting the plugin
//! parses and copies nothing, and a lookup touches only the language asked for. On `wasm32`,
//! built-in tables carry English (`"en"`) alone so `Table::get` returns `None` for other languages
//! and callers (`i18n`, `sources::builtin_message`) fall back to `"en"` cleanly. A folder plugin's
//! files are parsed one language at a time, the first time a string is read in it. Either way a
//! language's machine-translated fill (`locales/fill/<lang>.json`) is under its own file.

use std::borrow::Cow;
use std::cmp::Ordering;
use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};

/// Embedded English catalog paired with a host loader for the full multi-language table, invoked
/// lazily on the first non-English lookup.
#[derive(Clone, Copy)]
pub struct LazyCatalog {
    pub id: &'static str,
    pub english: &'static [u8],
    pub load: fn(&str, &'static [u8]) -> &'static [u8],
}

impl std::fmt::Debug for LazyCatalog {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("LazyCatalog")
            .field("id", &self.id)
            .field("english_len", &self.english.len())
            .finish_non_exhaustive()
    }
}

#[derive(Clone)]
pub enum Catalogs {
    Table(&'static [u8]),
    Lazy(&'static LazyCatalog),
    Folder(Arc<Folder>),
}

impl Default for Catalogs {
    fn default() -> Self {
        Catalogs::Table(&[])
    }
}

type Catalog = Arc<BTreeMap<String, String>>;

/// A folder plugin's files (shared zero-copy with `Origin::Dir`), and the languages parsed so
/// far (including `None` for missing languages so repeated lookups never rescan `files`).
#[derive(Default)]
pub struct Folder {
    files: Arc<[(String, String)]>,
    parsed: Mutex<BTreeMap<String, Option<Catalog>>>,
}

impl Catalogs {
    /// The catalogs among a plugin folder's `files`: flat objects of strings.
    pub fn folder(files: &[(String, String)]) -> Catalogs {
        let locale_files: Arc<[(String, String)]> = files
            .iter()
            .filter(|(path, _)| path.starts_with("locales/") && path.ends_with(".json"))
            .cloned()
            .collect();
        Self::folder_shared(locale_files)
    }

    /// The catalogs among a plugin folder's `files`, sharing `Origin::Dir`'s backing `Arc`
    /// without cloning locale JSON buffers.
    pub fn folder_shared(files: Arc<[(String, String)]>) -> Catalogs {
        Catalogs::Folder(Arc::new(Folder { files, parsed: Mutex::default() }))
    }

    /// Message `key` in language `lang`.
    pub fn get(&self, lang: &str, key: &str) -> Option<Cow<'static, str>> {
        match self {
            Catalogs::Table(t) => Table(t).get(lang, key).map(Cow::Borrowed),
            Catalogs::Lazy(lazy) => {
                let bytes = if lang == "en" { lazy.english } else { (lazy.load)(lazy.id, lazy.english) };
                Table(bytes).get(lang, key).map(Cow::Borrowed)
            }
            Catalogs::Folder(f) => f.language(lang)?.get(key).cloned().map(Cow::Owned),
        }
    }
}

impl Folder {
    /// Language `lang`'s strings, parsed on first use; None when the plugin has no file for it.
    fn language(&self, lang: &str) -> Option<Catalog> {
        let cached = self.parsed.lock().unwrap_or_else(|e| e.into_inner()).get(lang).cloned();
        if let Some(found) = cached {
            return found;
        }
        // `fill/<lang>`: machine translations of what the plugin's own file lacks, under it.
        let mut own_text = None;
        let mut fill_text = None;
        for (path, text) in self.files.iter() {
            let Some(rel) = path.strip_prefix("locales/").and_then(|s| s.strip_suffix(".json")) else {
                continue;
            };
            if rel == lang {
                own_text = Some(text.as_str());
            } else if rel.strip_prefix("fill/") == Some(lang) {
                fill_text = Some(text.as_str());
            }
        }
        let own = own_text.and_then(parse_string_map);
        let fill = fill_text.and_then(parse_string_map);
        let entry = if own.is_none() && fill.is_none() {
            None
        } else {
            let mut strings = fill.unwrap_or_default();
            strings.extend(own.unwrap_or_default());
            Some(Arc::new(strings))
        };
        let prev = self
            .parsed
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(lang.to_owned(), entry.clone());
        drop(prev);
        entry
    }
}

/// Parses a flat JSON object of strings directly without allocating an intermediate `Value` DOM,
/// skipping any non-string entries (matching `Value::as_object` + `Value::as_str`).
fn parse_string_map(text: &str) -> Option<BTreeMap<String, String>> {
    use serde::de::{self, IgnoredAny, MapAccess, SeqAccess, Visitor};

    struct OptString(Option<String>);

    impl<'de> serde::Deserialize<'de> for OptString {
        fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
            struct OptStringVisitor;

            impl<'de> Visitor<'de> for OptStringVisitor {
                type Value = OptString;

                fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                    f.write_str("any JSON value")
                }

                fn visit_str<E: de::Error>(self, v: &str) -> Result<Self::Value, E> {
                    Ok(OptString(Some(v.to_owned())))
                }

                fn visit_string<E: de::Error>(self, v: String) -> Result<Self::Value, E> {
                    Ok(OptString(Some(v)))
                }

                fn visit_bool<E: de::Error>(self, _: bool) -> Result<Self::Value, E> {
                    Ok(OptString(None))
                }

                fn visit_i64<E: de::Error>(self, _: i64) -> Result<Self::Value, E> {
                    Ok(OptString(None))
                }

                fn visit_u64<E: de::Error>(self, _: u64) -> Result<Self::Value, E> {
                    Ok(OptString(None))
                }

                fn visit_f64<E: de::Error>(self, _: f64) -> Result<Self::Value, E> {
                    Ok(OptString(None))
                }

                fn visit_unit<E: de::Error>(self) -> Result<Self::Value, E> {
                    Ok(OptString(None))
                }

                fn visit_none<E: de::Error>(self) -> Result<Self::Value, E> {
                    Ok(OptString(None))
                }

                fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<Self::Value, A::Error> {
                    while seq.next_element::<IgnoredAny>()?.is_some() {}
                    Ok(OptString(None))
                }

                fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Self::Value, A::Error> {
                    while map.next_entry::<IgnoredAny, IgnoredAny>()?.is_some() {}
                    Ok(OptString(None))
                }
            }

            deserializer.deserialize_any(OptStringVisitor)
        }
    }

    struct StringMap(BTreeMap<String, String>);

    impl<'de> serde::Deserialize<'de> for StringMap {
        fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
            struct StringMapVisitor;

            impl<'de> Visitor<'de> for StringMapVisitor {
                type Value = StringMap;

                fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                    f.write_str("a JSON object of strings")
                }

                fn visit_map<A: MapAccess<'de>>(self, mut access: A) -> Result<Self::Value, A::Error> {
                    let mut out = BTreeMap::new();
                    while let Some((key, OptString(val))) = access.next_entry::<String, OptString>()? {
                        match val {
                            Some(s) => {
                                out.insert(key, s);
                            }
                            None => {
                                out.remove(&key);
                            }
                        }
                    }
                    Ok(StringMap(out))
                }
            }

            deserializer.deserialize_map(StringMapVisitor)
        }
    }

    serde_json::from_str::<StringMap>(text).ok().map(|m| m.0)
}

/// `catalog_table`'s layout: `u32`s `[langs, keys]`, per language (name offset, name length,
/// entries offset), per key (offset, length) in sorted order, per language one (offset, length)
/// per key (length `u32::MAX` when missing), then the UTF-8 the offsets point into.
struct Table(&'static [u8]);

impl Table {
    fn get(&self, lang: &str, key: &str) -> Option<&'static str> {
        let (langs, keys) = (self.word(0)? as usize, self.word(1)? as usize);
        let lang = find(langs, |i| self.text(2 + i * 3).map(|l| l.cmp(lang)))?;
        let entries = self.word(2 + lang * 3 + 2)? as usize / 4;
        let key = find(keys, |i| self.text(2 + langs * 3 + i * 2).map(|k| k.cmp(key)))?;
        self.text(entries + key * 2)
    }

    fn word(&self, i: usize) -> Option<u32> {
        self.0.get(i * 4..i * 4 + 4).and_then(|b| <[u8; 4]>::try_from(b).ok()).map(u32::from_le_bytes)
    }

    /// The string whose (offset, length) is at word `i`.
    fn text(&self, i: usize) -> Option<&'static str> {
        let (at, len) = (self.word(i)? as usize, self.word(i + 1)?);
        if len == u32::MAX {
            return None;
        }
        std::str::from_utf8(self.0.get(at..at + len as usize)?).ok()
    }
}

/// The index in `0..n` whose item `cmp` finds equal, by binary search over sorted items.
fn find(n: usize, cmp: impl Fn(usize) -> Option<Ordering>) -> Option<usize> {
    let (mut lo, mut hi) = (0, n);
    while lo < hi {
        let mid = (lo + hi) / 2;
        match cmp(mid)? {
            Ordering::Less => lo = mid + 1,
            Ordering::Greater => hi = mid,
            Ordering::Equal => return Some(mid),
        }
    }
    None
}
