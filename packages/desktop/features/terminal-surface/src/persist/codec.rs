//! Persisted terminal workspace models (`StoredPty`, `StoredWorkspace`) and base64url key codec.

use opencode_kit::json::__serde::de::{self, Deserialize};
use opencode_kit::json::__serde::ser::{Serialize, SerializeMap, Serializer};
use opencode_kit::json::lenient::{
    KeyStr, LenientBool, LenientI64, LenientString, LenientU64, lenient_arms, map_visitor,
    seq_visitor,
};
use rustc_hash::{FxHashMap, FxHashSet};
use serde_json::{Value, json};
use terminal::RestoreState;

use crate::MAX_TERMINAL_WORKSPACES;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StoredPty {
    pub id: String,
    pub title: String,
    pub title_number: usize,
    pub custom_title: bool,
    pub cols: Option<u16>,
    pub rows: Option<u16>,
    pub scroll_y: Option<usize>,
    pub cursor: Option<i64>,
    pub buffer: Option<String>,
}

impl StoredPty {
    pub fn to_json(&self) -> Value {
        let mut obj = serde_json::Map::new();
        obj.insert("id".into(), json!(self.id));
        obj.insert("title".into(), json!(self.title));
        obj.insert("titleNumber".into(), json!(self.title_number));
        if self.custom_title {
            obj.insert("customTitle".into(), json!(true));
        }
        if let Some(c) = self.cols {
            obj.insert("cols".into(), json!(c));
        }
        if let Some(r) = self.rows {
            obj.insert("rows".into(), json!(r));
        }
        if let Some(y) = self.scroll_y {
            obj.insert("scrollY".into(), json!(y));
        }
        if let Some(cur) = self.cursor {
            obj.insert("cursor".into(), json!(cur));
        }
        if let Some(buf) = &self.buffer
            && !buf.is_empty()
        {
            obj.insert("buffer".into(), json!(buf));
        }
        Value::Object(obj)
    }

    pub fn from_json(v: &Value) -> Option<Self> {
        Self::from_json_with(v, true)
    }

    /// Parses tab metadata without cloning the 2,000-row serialized VT `buffer` into memory.
    pub fn from_json_meta(v: &Value) -> Option<Self> {
        Self::from_json_with(v, false)
    }

    fn from_json_with(v: &Value, include_buffer: bool) -> Option<Self> {
        let id = v["id"].as_str()?.trim();
        if id.is_empty() {
            return None;
        }
        let title = v["title"].as_str().unwrap_or("").to_owned();
        let raw_num = v["titleNumber"].as_u64().unwrap_or(0) as usize;
        let title_number = if raw_num > 0 { raw_num } else { number_from_title(&title).unwrap_or(0) };
        let custom_title = v["customTitle"].as_bool().unwrap_or(false);
        let cols = v["cols"].as_u64().and_then(|n| u16::try_from(n).ok()).filter(|&n| n > 0);
        let rows = v["rows"].as_u64().and_then(|n| u16::try_from(n).ok()).filter(|&n| n > 0);
        let scroll_y = v["scrollY"].as_u64().map(|n| n as usize);
        let cursor = v["cursor"].as_i64();
        let buffer = include_buffer
            .then(|| v["buffer"].as_str().filter(|s| !s.is_empty()).map(str::to_owned))
            .flatten();
        Some(Self { id: id.to_owned(), title, title_number, custom_title, cols, rows, scroll_y, cursor, buffer })
    }

    pub fn to_restore_state(&self) -> RestoreState {
        RestoreState {
            buffer: self.buffer.as_deref().unwrap_or("").as_bytes().to_vec(),
            cols: self.cols,
            rows: self.rows,
            scroll_y: self.scroll_y,
            cursor: self.cursor,
        }
    }

    pub(crate) fn heap_bytes(&self) -> usize {
        self.id
            .capacity()
            .saturating_add(self.title.capacity())
            .saturating_add(self.buffer.as_ref().map_or(0, String::capacity))
    }
}

impl Serialize for StoredPty {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let buf = self.buffer.as_deref().filter(|b| !b.is_empty());
        let len = 3
            + usize::from(self.custom_title)
            + usize::from(self.cols.is_some())
            + usize::from(self.rows.is_some())
            + usize::from(self.scroll_y.is_some())
            + usize::from(self.cursor.is_some())
            + usize::from(buf.is_some());
        let mut map = serializer.serialize_map(Some(len))?;
        map.serialize_entry("id", &self.id)?;
        map.serialize_entry("title", &self.title)?;
        map.serialize_entry("titleNumber", &self.title_number)?;
        if self.custom_title {
            map.serialize_entry("customTitle", &true)?;
        }
        if let Some(c) = self.cols {
            map.serialize_entry("cols", &c)?;
        }
        if let Some(r) = self.rows {
            map.serialize_entry("rows", &r)?;
        }
        if let Some(y) = self.scroll_y {
            map.serialize_entry("scrollY", &y)?;
        }
        if let Some(cur) = self.cursor {
            map.serialize_entry("cursor", &cur)?;
        }
        if let Some(buf) = buf {
            map.serialize_entry("buffer", buf)?;
        }
        map.end()
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct StoredWorkspace {
    pub active: Option<String>,
    pub all: Vec<StoredPty>,
}

impl StoredWorkspace {
    pub fn to_json(&self) -> Value {
        let all: Vec<Value> = self.all.iter().map(StoredPty::to_json).collect();
        json!({
            "active": self.active,
            "all": all,
        })
    }

    pub fn from_json(v: &Value) -> Self {
        Self::from_json_with(v, true)
    }

    /// Parses workspace metadata without pinning persisted 2,000-row VT buffers in `TerminalPane::stored`.
    pub fn from_json_meta(v: &Value) -> Self {
        Self::from_json_with(v, false)
    }

    /// Streams workspace metadata directly from JSON text without building a `serde_json::Value` DOM
    /// or allocating persisted 2,000-row VT `buffer` strings.
    pub fn parse_meta_str(raw: &str) -> Result<Self, serde_json::Error> {
        let mut de = serde_json::Deserializer::from_str(raw);
        let sw = MetaWorkspace::deserialize(&mut de)?.0;
        de.end()?;
        Ok(sw)
    }

    fn from_json_with(v: &Value, include_buffer: bool) -> Self {
        let arr = v["all"].as_array();
        let cap = arr.map_or(0, Vec::len);
        let mut seen = FxHashSet::with_capacity_and_hasher(cap, Default::default());
        let mut all = Vec::with_capacity(cap);
        if let Some(arr) = arr {
            for item in arr {
                if let Some(pty) = StoredPty::from_json_with(item, include_buffer)
                    && seen.insert(pty.id.clone())
                {
                    all.push(pty);
                }
            }
        }
        let active = resolve_active(v["active"].as_str(), all.iter().map(|p| p.id.as_str()));
        Self { active, all }
    }

    pub(crate) fn estimated_bytes(&self) -> usize {
        let tab_heap: usize = self.all.iter().map(StoredPty::heap_bytes).fold(0, usize::saturating_add);
        std::mem::size_of::<Self>()
            .saturating_add(self.active.as_ref().map_or(0, String::capacity))
            .saturating_add(self.all.capacity().saturating_mul(std::mem::size_of::<StoredPty>()))
            .saturating_add(tab_heap)
    }
}

impl Serialize for StoredWorkspace {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let mut map = serializer.serialize_map(Some(2))?;
        map.serialize_entry("active", &self.active)?;
        map.serialize_entry("all", &self.all)?;
        map.end()
    }
}

/// Zero-alloc strict ignorer using `deserialize_any` so unpaired surrogate escapes (e.g.
/// `\uD800`) and overflowed numbers (e.g. `1e999`) are rejected identically to
/// `serde_json::Value`, unlike `serde::de::IgnoredAny`.
struct StrictIgnored;

impl<'de> Deserialize<'de> for StrictIgnored {
    fn deserialize<D: de::Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        struct V;
        impl<'de> de::Visitor<'de> for V {
            lenient_arms!(StrictIgnored, StrictIgnored);
            fn visit_seq<A: de::SeqAccess<'de>>(self, mut seq: A) -> Result<Self::Value, A::Error> {
                while seq.next_element::<StrictIgnored>()?.is_some() {}
                Ok(StrictIgnored)
            }
            fn visit_map<A: de::MapAccess<'de>>(self, mut map: A) -> Result<Self::Value, A::Error> {
                while map.next_entry::<KeyStr<'de>, StrictIgnored>()?.is_some() {}
                Ok(StrictIgnored)
            }
        }
        d.deserialize_any(V)
    }
}

struct MetaPty(Option<StoredPty>);
map_visitor!('de, MetaPty, MetaPty(None), |map| {
    let mut id: Option<String> = None;
    let mut title: Option<String> = None;
    let mut raw_num: Option<u64> = None;
    let mut custom_title: Option<bool> = None;
    let mut cols: Option<u64> = None;
    let mut rows: Option<u64> = None;
    let mut scroll_y: Option<u64> = None;
    let mut cursor: Option<i64> = None;
    while let Some(k) = map.next_key::<KeyStr<'de>>()? {
        match &*k {
            "id" => id = map.next_value::<LenientString>()?.0,
            "title" => title = map.next_value::<LenientString>()?.0,
            "titleNumber" => raw_num = map.next_value::<LenientU64>()?.0,
            "customTitle" => custom_title = map.next_value::<LenientBool>()?.0,
            "cols" => cols = map.next_value::<LenientU64>()?.0,
            "rows" => rows = map.next_value::<LenientU64>()?.0,
            "scrollY" => scroll_y = map.next_value::<LenientU64>()?.0,
            "cursor" => cursor = map.next_value::<LenientI64>()?.0,
            _ => {
                map.next_value::<StrictIgnored>()?;
            }
        }
    }
    let Some(raw_id) = id else {
        return Ok(MetaPty(None));
    };
    let trimmed_id = raw_id.trim();
    if trimmed_id.is_empty() {
        return Ok(MetaPty(None));
    }
    let id = if trimmed_id.len() == raw_id.len() { raw_id } else { trimmed_id.to_owned() };
    let title = title.unwrap_or_default();
    let raw_num = raw_num.unwrap_or(0) as usize;
    let title_number = if raw_num > 0 { raw_num } else { number_from_title(&title).unwrap_or(0) };
    let custom_title = custom_title.unwrap_or(false);
    let cols = cols.and_then(|n| u16::try_from(n).ok()).filter(|&n| n > 0);
    let rows = rows.and_then(|n| u16::try_from(n).ok()).filter(|&n| n > 0);
    let scroll_y = scroll_y.map(|n| n as usize);
    Ok(MetaPty(Some(StoredPty {
        id,
        title,
        title_number,
        custom_title,
        cols,
        rows,
        scroll_y,
        cursor,
        buffer: None,
    })))
});

struct MetaPtyList(Vec<StoredPty>);
seq_visitor!('de, MetaPtyList, MetaPtyList(Vec::new()), |seq| {
    let cap = seq.size_hint().unwrap_or(0);
    let mut seen = FxHashSet::with_capacity_and_hasher(cap, Default::default());
    let mut all = Vec::with_capacity(cap);
    while let Some(MetaPty(pty)) = seq.next_element::<MetaPty>()? {
        if let Some(pty) = pty
            && seen.insert(pty.id.clone())
        {
            all.push(pty);
        }
    }
    Ok(MetaPtyList(all))
});

struct MetaWorkspace(StoredWorkspace);
map_visitor!('de, MetaWorkspace, MetaWorkspace(StoredWorkspace::default()), |map| {
    let mut active: Option<String> = None;
    let mut all: Vec<StoredPty> = Vec::new();
    while let Some(k) = map.next_key::<KeyStr<'de>>()? {
        match &*k {
            "active" => active = map.next_value::<LenientString>()?.0,
            "all" => all = map.next_value::<MetaPtyList>()?.0,
            _ => {
                map.next_value::<StrictIgnored>()?;
            }
        }
    }
    let active = resolve_active(active.as_deref(), all.iter().map(|p| p.id.as_str()));
    Ok(MetaWorkspace(StoredWorkspace { active, all }))
});

/// `(id, title, title_number, custom_title)` — lightweight metadata fingerprint without VT buffers.
pub(super) type TabMeta = (String, String, usize, bool);

#[derive(Clone, PartialEq, Eq)]
pub(super) struct WorkspaceMeta {
    active: Option<String>,
    tabs: Vec<TabMeta>,
}

pub(super) fn resolve_active<'a>(active: Option<&str>, mut ids: impl Iterator<Item = &'a str>) -> Option<String> {
    let first = ids.next()?;
    let chosen = active.filter(|&want| want == first || ids.any(|id| id == want)).unwrap_or(first);
    Some(chosen.to_owned())
}

impl WorkspaceMeta {
    pub(super) fn from_iter<'a>(active: Option<&str>, tabs: impl Iterator<Item = (&'a str, &'a str, usize, bool)>) -> Self {
        let tabs: Vec<TabMeta> = tabs.map(|(id, t, n, c)| (id.to_owned(), t.to_owned(), n, c)).collect();
        let active = resolve_active(active, tabs.iter().map(|t| t.0.as_str()));
        Self { active, tabs }
    }

    pub(super) fn from_stored(sw: &StoredWorkspace) -> Self {
        Self::from_iter(sw.active.as_deref(), sw.all.iter().map(|t| (t.id.as_str(), t.title.as_str(), t.title_number, t.custom_title)))
    }

    /// True when tab IDs, order, and active selection match (only tab titles/flags changed).
    pub(super) fn is_title_only_diff(&self, other: &Self) -> bool {
        self.active == other.active && self.tabs.len() == other.tabs.len() && self.tabs.iter().zip(&other.tabs).all(|(a, b)| a.0 == b.0)
    }

    pub(super) fn estimated_bytes(&self) -> usize {
        let tabs: usize = self
            .tabs
            .iter()
            .map(|(id, title, _, _)| id.capacity().saturating_add(title.capacity()))
            .fold(0, usize::saturating_add);
        std::mem::size_of::<Self>()
            .saturating_add(self.active.as_ref().map_or(0, String::capacity))
            .saturating_add(self.tabs.capacity().saturating_mul(std::mem::size_of::<TabMeta>()))
            .saturating_add(tabs)
    }
}

/// Hash-only change-detection digest (`u64` hash + byte len) replacing full retained JSON strings.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) struct RowDigest {
    hash: u64,
    len: usize,
}

impl RowDigest {
    pub(super) fn of(json: &str) -> Self {
        use std::hash::{DefaultHasher, Hasher};
        let mut h = DefaultHasher::new();
        h.write(json.as_bytes());
        Self { hash: h.finish(), len: json.len() }
    }
}

pub(super) fn fill_missing_buffers(tabs: &mut [StoredPty], raw: &Value) {
    let mut buffers: FxHashMap<String, String> =
        StoredWorkspace::from_json(raw).all.into_iter().filter_map(|p| p.buffer.map(|b| (p.id, b))).collect();
    for item in tabs {
        if item.buffer.is_none() {
            item.buffer = buffers.remove(&item.id);
        }
    }
}

pub fn number_from_title(title: &str) -> Option<usize> {
    let rest = title.strip_prefix("Terminal ")?;
    let n: usize = rest.parse().ok()?;
    (1..=MAX_TERMINAL_WORKSPACES).contains(&n).then_some(n)
}

/// A workspace's row, `workspace:<server>:<base64url(directory)>`, as the importer keyed the
/// old `terminals.json`'s.
pub(super) fn row_key(server_base: &str, dir: &str) -> String {
    format!("workspace:{server_base}:{}", base64url_encode(dir.as_bytes()))
}

pub(super) fn row_dir(key: &str, server_base: &str) -> Option<String> {
    let encoded = key.strip_prefix("workspace:")?.strip_prefix(server_base)?.strip_prefix(':')?;
    String::from_utf8(base64url_decode(encoded)?).ok()
}

fn base64url_encode(bytes: &[u8]) -> String {
    const ABC: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";
    let mut out = String::with_capacity((bytes.len() * 4).div_ceil(3));
    for chunk in bytes.chunks(3) {
        let n = (u32::from(chunk[0]) << 16)
            | (u32::from(*chunk.get(1).unwrap_or(&0)) << 8)
            | u32::from(*chunk.get(2).unwrap_or(&0));
        out.push(char::from(ABC[(n >> 18) as usize & 63]));
        out.push(char::from(ABC[(n >> 12) as usize & 63]));
        if chunk.len() > 1 {
            out.push(char::from(ABC[(n >> 6) as usize & 63]));
        }
        if chunk.len() > 2 {
            out.push(char::from(ABC[n as usize & 63]));
        }
    }
    out
}

fn base64url_decode(s: &str) -> Option<Vec<u8>> {
    let b = s.as_bytes();
    if b.len() % 4 == 1 {
        return None;
    }
    let val = |c: u8| match c {
        b'A'..=b'Z' => Some(u32::from(c - b'A')),
        b'a'..=b'z' => Some(u32::from(c - b'a' + 26)),
        b'0'..=b'9' => Some(u32::from(c - b'0' + 52)),
        b'-' => Some(62),
        b'_' => Some(63),
        _ => None,
    };
    let mut out = Vec::with_capacity(b.len() * 3 / 4);
    for chunk in b.chunks(4) {
        let v0 = val(chunk[0])?;
        let v1 = val(chunk[1])?;
        match chunk.len() {
            2 => {
                let n = (v0 << 18) | (v1 << 12);
                out.push((n >> 16) as u8);
            }
            3 => {
                let v2 = val(chunk[2])?;
                let n = (v0 << 18) | (v1 << 12) | (v2 << 6);
                out.push((n >> 16) as u8);
                out.push((n >> 8) as u8);
            }
            _ => {
                let v2 = val(chunk[2])?;
                let v3 = val(chunk[3])?;
                let n = (v0 << 18) | (v1 << 12) | (v2 << 6) | v3;
                out.push((n >> 16) as u8);
                out.push((n >> 8) as u8);
                out.push(n as u8);
            }
        }
    }
    Some(out)
}
