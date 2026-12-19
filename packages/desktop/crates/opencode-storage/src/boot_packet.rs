//! The boot packet: everything the first frame is built from, as one record of entries the
//! UI thread borrows from, nothing decoded until asked. The native backend keeps it as a row the
//! writer rebuilds (`native::boot_record`) and reads it raw before SQLite opens; the web backend
//! builds it from the state it read at open. Same bytes, same lookups, on both.

use std::ops::Range;

use crate::WindowFrame;

/// The record's format. It moves on when a build changes what the record holds, so a record an
/// older build wrote isn't trusted: it reads as malformed and that launch reads SQLite, which
/// rebuilds it. `RNB2`: the plugin slice holds the shown sessions' values (`RNB1` never did, and
/// answered "nothing stored" for them).
pub(crate) const MAGIC: &[u8; 4] = b"RNB2";
pub(crate) const HEAD: usize = 24;
/// A visible draft or session preview larger than this stays out of the record; the app reads
/// it from the full store after stage B.
pub(crate) const DOC_CAP: usize = 64 * 1024;
#[cfg(not(target_arch = "wasm32"))]
pub(crate) const PREVIEW_CAP: usize = 256 * 1024;
/// Window keys the first frame doesn't draw from (closed tabs, migration leftovers): they load
/// with the rest.
pub(crate) const LAZY_KEYS: [&str; 6] = ["tabs.closed", "rune.closedDrafts", "legacy", "side.rest", "browser.tabs.rest", "browser.tabs.icons"];
/// Sentinel for an unoccupied slot in [`BootPacket::index`]. `BootPacket::parse` enforces
/// `count <= len / 12` with `len: u32`, so every entry index is strictly less than `u32::MAX`.
const EMPTY_SLOT: u32 = u32::MAX;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum Kind {
    State = 1,
    Document = 2,
    Window = 3,
    Plugin = 4,
    Trust = 5,
    Preview = 6,
    /// A plugin value the first frame may read (`plugins::boot_slice`).
    PluginValue = 7,
    /// A plugin value too large for the record: only the database has it.
    Omitted = 8,
    /// The record answers for the plugins (their files were imported).
    Covered = 9,
    /// A session a window shows: its plugin values are in the record.
    Shown = 10,
    /// Where the draft journal is (native: `native::journal::Location`).
    #[cfg(not(target_arch = "wasm32"))]
    Journal = 12,
    /// A shown draft's revision in the database (`draft_rev`), whether or not it has a document.
    #[cfg(not(target_arch = "wasm32"))]
    DraftRev = 13,
    /// The journal instance the run that wrote this record kept (its 8 bytes): a record rebuilt by
    /// a run without the journal (an older build, a platform it was off on) has none.
    #[cfg(not(target_arch = "wasm32"))]
    JournalOwner = 14,
}

#[derive(Clone, Debug)]
pub(crate) struct Entry {
    kind: u8,
    pub(crate) a: Range<usize>,
    pub(crate) b: Range<usize>,
    pub(crate) value: Range<usize>,
}

/// What stage A hands the UI thread: the record's bytes and an index into them. Lookups borrow;
/// nothing is decoded until asked for.
#[derive(Clone, Debug, Default)]
pub struct BootPacket {
    bytes: Vec<u8>,
    entries: Vec<Entry>,
    /// Open-addressed hash table (power-of-two length, load factor `<= 0.5`, empty when unindexed)
    /// mapping `(kind, a)` for single-key kinds (`Document`, `Window`) and `(kind, a, b)` for
    /// two-key kinds (`State`, `Preview`, `PluginValue`, `Omitted`) to the first matching index in
    /// `entries`, or [`EMPTY_SLOT`].
    index: Vec<u32>,
    /// Whether any `Kind::Covered` entry is present in `entries`.
    plugins_covered: bool,
    /// Byte ranges into `bytes` for every `Kind::Shown` entry's `a` field, in record order.
    shown_ranges: Vec<Range<usize>>,
    /// Where the record came from: a raw read, SQLite, or nowhere (a new profile).
    pub source: BootSource,
    /// Nanoseconds from the open's start to the packet, and the parts.
    pub read_ns: u64,
    pub decode_ns: u64,
    /// Shown drafts the journal held newer than the record: the first frame shows these.
    pub(crate) overlay: Vec<(String, String)>,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum BootSource {
    #[default]
    Empty,
    Raw,
    Sqlite,
    /// Another process holds the file: the last checkpoint's record, read raw. Nothing this run
    /// changes is saved.
    Checkpoint,
    /// Another process holds the file and won't let it be read: a first-run screen. The saved
    /// state is untouched; nothing this run changes is saved.
    Denied,
}

impl BootSource {
    /// The run paints what isn't the saved state as it is, and saves nothing.
    pub fn held(self) -> bool {
        matches!(self, BootSource::Checkpoint | BootSource::Denied)
    }
}

impl BootPacket {
    /// Indexes `bytes` (a whole record, header included); none when it's malformed.
    pub fn parse(bytes: Vec<u8>) -> Option<BootPacket> {
        let head = bytes.get(..HEAD)?;
        if &head[..4] != MAGIC {
            return None;
        }
        let count = u32::from_le_bytes(head[8..12].try_into().ok()?) as usize;
        let len = u32::from_le_bytes(head[12..16].try_into().ok()?) as usize;
        let sum = u64::from_le_bytes(head[16..24].try_into().ok()?);
        let end = HEAD.checked_add(len)?;
        let payload = bytes.get(HEAD..end)?;
        if count > len / 12 {
            return None;
        }
        if twox_hash::XxHash3_64::oneshot(payload) != sum {
            return None;
        }
        let cap = if count == 0 {
            0
        } else {
            count.checked_mul(2)?.max(8).checked_next_power_of_two()?
        };
        let mut entries = Vec::with_capacity(count);
        let mut index = vec![EMPTY_SLOT; cap];
        let mut plugins_covered = false;
        let mut shown_ranges = Vec::new();
        let mut at = HEAD;
        for _ in 0..count {
            let start = at.checked_add(12)?;
            if start > end {
                return None;
            }
            let h = bytes.get(at..start)?;
            let (a, b, v) = (usize::from(u16::from_le_bytes([h[2], h[3]])), usize::from(u16::from_le_bytes([h[4], h[5]])), u32::from_le_bytes(h[8..12].try_into().ok()?) as usize);
            let a_end = start.checked_add(a)?;
            let b_end = a_end.checked_add(b)?;
            let v_end = b_end.checked_add(v)?;
            if v_end > end {
                return None;
            }
            let kind = h[0];
            let a_range = start..a_end;
            let b_range = a_end..b_end;
            if kind == Kind::Covered as u8 {
                plugins_covered = true;
            } else if kind == Kind::Shown as u8 {
                shown_ranges.push(a_range.clone());
            } else if let Some(uses_b) = indexed_kind(kind) {
                let a_str = std::str::from_utf8(&bytes[a_range.clone()]).unwrap_or_default();
                let b_str = uses_b
                    .then(|| std::str::from_utf8(&bytes[b_range.clone()]).unwrap_or_default());
                insert_index(&mut index, &bytes, &entries, kind, a_str, b_str);
            }
            entries.push(Entry { kind, a: a_range, b: b_range, value: b_end..v_end });
            at = v_end;
        }
        (at == end).then_some(BootPacket {
            bytes,
            entries,
            index,
            plugins_covered,
            shown_ranges,
            ..BootPacket::default()
        })
    }

    pub fn generation(&self) -> u32 {
        self.bytes.get(4..8).and_then(|b| b.try_into().ok()).map_or(0, u32::from_le_bytes)
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    pub(crate) fn str_of(&self, r: &Range<usize>) -> &str {
        std::str::from_utf8(&self.bytes[r.clone()]).unwrap_or_default()
    }

    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    pub(crate) fn bytes_of(&self, e: &Entry) -> &[u8] {
        &self.bytes[e.value.clone()]
    }

    pub(crate) fn of(&self, kind: Kind) -> impl Iterator<Item = &Entry> {
        self.entries.iter().filter(move |e| e.kind == kind as u8)
    }

    fn find_entry(&self, kind: Kind, a: &str, b: Option<&str>) -> Option<&Entry> {
        if self.index.is_empty() {
            return None;
        }
        let kind = kind as u8;
        let mask = self.index.len() - 1;
        let mut slot = (hash_key(kind, a, b) as usize) & mask;
        loop {
            let cur = self.index[slot];
            if cur == EMPTY_SLOT {
                return None;
            }
            let e = &self.entries[cur as usize];
            if entry_matches(&self.bytes, e, kind, a, b) {
                return Some(e);
            }
            slot = (slot + 1) & mask;
        }
    }

    /// `O(1)` first-match lookup for indexed two-key kinds (`State`, `Preview`, `PluginValue`,
    /// `Omitted`).
    pub(crate) fn find_pair(&self, kind: Kind, a: &str, b: &str) -> Option<&Entry> {
        self.find_entry(kind, a, Some(b))
    }

    pub(crate) fn is_plugins_covered(&self) -> bool {
        self.plugins_covered
    }

    pub(crate) fn has_shown(&self, session: &str) -> bool {
        self.shown_ranges.iter().any(|r| bytes_str_eq(&self.bytes[r.clone()], session))
    }

    /// A `state` value (JSON text) of a boot namespace.
    pub fn state(&self, name: &str, key: &str) -> Option<&str> {
        self.find_entry(Kind::State, name, Some(key)).map(|e| self.str_of(&e.value))
    }

    /// Every `(key, value)` of namespace `name` in the record.
    pub fn namespace<'a>(&'a self, name: &'a str) -> impl Iterator<Item = (&'a str, &'a str)> + 'a {
        self.of(Kind::State).filter(move |e| bytes_str_eq(&self.bytes[e.a.clone()], name)).map(|e| (self.str_of(&e.b), self.str_of(&e.value)))
    }

    /// The `opencode.window.<id>.dat` namespaces in the record.
    pub fn window_namespaces(&self) -> Vec<&str> {
        let mut names: Vec<&str> = self.of(Kind::State).map(|e| self.str_of(&e.a)).filter(|n| n.starts_with("opencode.window.")).collect();
        names.dedup();
        names
    }

    /// A visible draft's text (`draft_document(window, tab_key)`).
    pub fn document(&self, key: &str) -> Option<&str> {
        if let Some((_, text)) = self.overlay.iter().find(|(k, _)| k == key) {
            return Some(text);
        }
        self.find_entry(Kind::Document, key, None).map(|e| self.str_of(&e.value))
    }

    pub fn frame(&self, window: &str) -> Option<WindowFrame> {
        self.find_entry(Kind::Window, window, None).and_then(|e| decode_frame(&self.bytes[e.value.clone()]))
    }

    pub fn frames(&self) -> impl Iterator<Item = (&str, WindowFrame)> {
        self.of(Kind::Window).filter_map(|e| Some((self.str_of(&e.a), decode_frame(&self.bytes[e.value.clone()])?)))
    }

    /// The plugin enable overrides.
    pub fn plugins(&self) -> impl Iterator<Item = (&str, bool)> {
        self.of(Kind::Plugin).map(|e| (self.str_of(&e.a), self.bytes.get(e.value.start) == Some(&1)))
    }

    pub fn trusted(&self) -> impl Iterator<Item = (&str, &str)> {
        self.of(Kind::Trust).map(|e| (self.str_of(&e.a), self.str_of(&e.value)))
    }

    /// The preview of the session a window shows: its `updated_at` and bytes, borrowed.
    pub fn preview(&self, server: &str, session: &str) -> Option<(i64, &[u8])> {
        let e = self.find_entry(Kind::Preview, server, Some(session))?;
        let v = &self.bytes[e.value.clone()];
        Some((i64::from_le_bytes(v.get(..8)?.try_into().ok()?), &v[8..]))
    }

    /// Puts what the packet holds into `cache` where it has nothing (an open that failed after
    /// the first frame was built from the packet: memory keeps what the screen shows).
    #[cfg(not(target_arch = "wasm32"))]
    pub(crate) fn fill_cache(&self, cache: &mut crate::cache::Cache) {
        for e in self.of(Kind::State) {
            let (name, key) = (self.str_of(&e.a), self.str_of(&e.b));
            if matches!(cache.get(name, key), crate::Lookup::Ready(None)) {
                cache.set(name, key.to_owned(), Some(self.str_of(&e.value).into()));
            }
        }
        for (key, text) in &self.overlay {
            cache.docs.entry(key.clone()).or_insert_with(|| crate::cache::Doc::Present(text.as_str().into()));
        }
        for e in self.of(Kind::Document) {
            cache.docs.entry(self.str_of(&e.a).to_owned()).or_insert_with(|| crate::cache::Doc::Present(self.str_of(&e.value).into()));
        }
        for (id, f) in self.frames() {
            cache.windows.entry(id.to_owned()).or_insert(f);
        }
        for (id, on) in self.plugins() {
            cache.plugins.entry(id.to_owned()).or_insert(on);
        }
        for (id, sha) in self.trusted() {
            cache.trust.entry(id.to_owned()).or_insert_with(|| sha.to_owned());
        }
        for (name, key, value) in self.plugin_values() {
            if matches!(cache.get(name, key), crate::Lookup::Ready(None)) {
                cache.set(name, key.to_owned(), Some(value.into()));
            }
        }
    }
    pub fn len(&self) -> usize {
        self.bytes.len()
    }

    /// A first-run screen for a file another process won't let this one read.
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    pub(crate) fn held_empty() -> BootPacket {
        BootPacket { source: BootSource::Denied, ..BootPacket::default() }
    }

    /// The entries a first frame is built from: two records with the same ones show the same
    /// first frame. The journal's bookkeeping (where it is, which run kept it) is left out: a
    /// record rebuilt by a run without the journal (a held run, `owe.want_journal`) has none.
    #[cfg(not(target_arch = "wasm32"))]
    pub(crate) fn shown_entries(&self) -> impl Iterator<Item = (u8, &[u8], &[u8], &[u8])> + '_ {
        self.entries
            .iter()
            .filter(|e| e.kind != Kind::Journal as u8 && e.kind != Kind::JournalOwner as u8)
            .map(|e| (e.kind, &self.bytes[e.a.clone()], &self.bytes[e.b.clone()], &self.bytes[e.value.clone()]))
    }
}

/// Returns `Some(true)` for kinds indexed by `(kind, a, b)`, `Some(false)` for kinds indexed by
/// `(kind, a)` alone (matching callers that ignore `e.b`), and `None` for unindexed kinds.
fn indexed_kind(kind: u8) -> Option<bool> {
    const STATE: u8 = Kind::State as u8;
    const DOCUMENT: u8 = Kind::Document as u8;
    const WINDOW: u8 = Kind::Window as u8;
    const PREVIEW: u8 = Kind::Preview as u8;
    const PLUGIN_VALUE: u8 = Kind::PluginValue as u8;
    const OMITTED: u8 = Kind::Omitted as u8;
    match kind {
        STATE | PREVIEW | PLUGIN_VALUE | OMITTED => Some(true),
        DOCUMENT | WINDOW => Some(false),
        _ => None,
    }
}

/// Domain-separated 64-bit hash for an indexed `(kind, a)` or `(kind, a, b)` lookup key.
/// Uses `oneshot_with_seed` (available without `twox-hash`'s `alloc` feature) and mixes `kind`,
/// `a.len()`, and `b.is_some()` into the seed so `("ab", "c")` and `("a", "bc")` stay separated.
fn hash_key(kind: u8, a: &str, b: Option<&str>) -> u64 {
    let a_len = (a.len() as u64) << 1;
    let seed = (u64::from(kind) << 48) ^ a_len ^ u64::from(b.is_some());
    let h = twox_hash::XxHash3_64::oneshot_with_seed(seed, a.as_bytes());
    match b {
        Some(b) => twox_hash::XxHash3_64::oneshot_with_seed(h ^ 0x9e37_79b9_7f4a_7c15, b.as_bytes()),
        None => h,
    }
}

/// Matches `std::str::from_utf8(raw).unwrap_or_default() == s` without UTF-8 validation on the
/// common valid-UTF-8 path: because `s` is already valid UTF-8, byte equality implies UTF-8
/// validity, and invalid UTF-8 only ever equals `""`.
fn bytes_str_eq(raw: &[u8], s: &str) -> bool {
    raw == s.as_bytes() || (s.is_empty() && std::str::from_utf8(raw).is_err())
}

fn entry_matches(bytes: &[u8], e: &Entry, kind: u8, a: &str, b: Option<&str>) -> bool {
    e.kind == kind && bytes_str_eq(&bytes[e.a.clone()], a) && b.is_none_or(|key_b| bytes_str_eq(&bytes[e.b.clone()], key_b))
}

fn insert_index(index: &mut [u32], bytes: &[u8], entries: &[Entry], kind: u8, a: &str, b: Option<&str>) {
    let entry_idx = entries.len() as u32;
    let mask = index.len() - 1;
    let mut slot = (hash_key(kind, a, b) as usize) & mask;
    loop {
        let cur = index[slot];
        if cur == EMPTY_SLOT {
            index[slot] = entry_idx;
            return;
        }
        // Keep the first matching entry to preserve `Iterator::find` semantics on duplicates.
        if entry_matches(bytes, &entries[cur as usize], kind, a, b) {
            return;
        }
        slot = (slot + 1) & mask;
    }
}

pub(crate) fn encode_frame(f: &WindowFrame) -> [u8; 36] {
    let mut out = [0u8; 36];
    let d = f.display.unwrap_or([0; 4]);
    let flags = u32::from(f.x.is_some()) | u32::from(f.y.is_some()) << 1 | u32::from(f.maximized) << 2 | u32::from(f.full_screen) << 3 | u32::from(f.display.is_some()) << 4;
    let words: [u32; 9] = [f.x.unwrap_or(0) as u32, f.y.unwrap_or(0) as u32, f.width, f.height, d[0] as u32, d[1] as u32, d[2] as u32, d[3] as u32, flags];
    for (i, w) in words.iter().enumerate() {
        out[i * 4..i * 4 + 4].copy_from_slice(&w.to_le_bytes());
    }
    out
}

fn decode_frame(v: &[u8]) -> Option<WindowFrame> {
    let w = |i: usize| v.get(i * 4..i * 4 + 4).and_then(|b| b.try_into().ok()).map(u32::from_le_bytes);
    let flags = w(8)?;
    let int = |i: usize| w(i).map(|x| x as i32);
    Some(WindowFrame {
        x: (flags & 1 != 0).then_some(int(0)?),
        y: (flags & 2 != 0).then_some(int(1)?),
        width: w(2)?,
        height: w(3)?,
        maximized: flags & 4 != 0,
        full_screen: flags & 8 != 0,
        display: (flags & 16 != 0).then_some([int(4)?, int(5)?, int(6)?, int(7)?]),
    })
}

pub(crate) struct Writer {
    pub(crate) buf: Vec<u8>,
    pub(crate) count: u32,
}

impl Writer {
    /// The record: header (magic, generation, count, length, xxh3) then the entries.
    pub(crate) fn finish(mut self, generation: u32) -> Vec<u8> {
        let payload_len = (self.buf.len() - HEAD) as u32;
        let sum = twox_hash::XxHash3_64::oneshot(&self.buf[HEAD..]);
        self.buf[..4].copy_from_slice(MAGIC);
        self.buf[4..8].copy_from_slice(&generation.to_le_bytes());
        self.buf[8..12].copy_from_slice(&self.count.to_le_bytes());
        self.buf[12..16].copy_from_slice(&payload_len.to_le_bytes());
        self.buf[16..24].copy_from_slice(&sum.to_le_bytes());
        self.buf
    }

    pub(crate) fn push(&mut self, kind: Kind, a: &str, b: &str, value: &[u8]) {
        let (Ok(al), Ok(bl), Ok(vl)) = (u16::try_from(a.len()), u16::try_from(b.len()), u32::try_from(value.len())) else { return };
        self.buf.push(kind as u8);
        self.buf.push(0);
        self.buf.extend_from_slice(&al.to_le_bytes());
        self.buf.extend_from_slice(&bl.to_le_bytes());
        self.buf.extend_from_slice(&[0, 0]);
        self.buf.extend_from_slice(&vl.to_le_bytes());
        self.buf.extend_from_slice(a.as_bytes());
        self.buf.extend_from_slice(b.as_bytes());
        self.buf.extend_from_slice(value);
        self.count += 1;
    }
}

/// The record built from memory (the database couldn't open), so the first frame still draws
/// what the user had.
pub(crate) fn from_cache(cache: &crate::cache::Cache) -> BootPacket {
    let mut w = Writer { buf: vec![0u8; HEAD], count: 0 };
    let mut shown: Vec<String> = Vec::new();
    for (name, ns) in &cache.state {
        let crate::cache::Namespace::Loaded { rows, .. } = ns else { continue };
        if !crate::is_boot_namespace(name) {
            continue;
        }
        for (key, value) in rows {
            let crate::cache::StateVal::Present(value) = value else { continue };
            if name.starts_with("opencode.window.") && LAZY_KEYS.contains(&key.as_str()) {
                continue;
            }
            w.push(Kind::State, name, key, value.as_bytes());
            let tab = (key == "tabs.recent").then(|| parse_recent_tab_key(value)).flatten();
            if let Some(tab) = &tab
                && let Some((_, session)) = session_of(tab)
            {
                shown.push(session.to_owned());
            }
            if let Some(tab) = tab
                && let Some(crate::cache::Doc::Present(text)) = cache.docs.get(&format!("{name}:draft:{tab}"))
                && text.len() <= DOC_CAP
            {
                w.push(Kind::Document, &format!("{name}:draft:{tab}"), "", text.as_bytes());
            }
        }
    }
    // Memory holds every namespace it knows whole: the plugin values it has are all there are.
    let shown: Vec<&str> = shown.iter().map(String::as_str).collect();
    let rows = cache.state.iter().filter_map(|(name, ns)| match ns {
        crate::cache::Namespace::Loaded { rows, .. } => Some(rows.iter().filter_map(move |(k, v)| match v {
            crate::cache::StateVal::Present(v) => Some((name.as_str(), k.as_str(), &**v)),
            crate::cache::StateVal::Stored => None,
        })),
        crate::cache::Namespace::Unloaded { .. } => None,
    });
    let rows: Vec<(&str, &str, &str)> = rows.flatten().filter(|(n, k, _)| crate::plugins::wanted(n, k, &shown)).collect();
    crate::plugins::boot_slice(&mut w, cache.complete, &shown, rows.into_iter().map(|(n, k, v)| (n, k, Some(v))));
    for (id, f) in &cache.windows {
        w.push(Kind::Window, id, "", &encode_frame(f));
    }
    for (id, on) in &cache.plugins {
        w.push(Kind::Plugin, id, "", &[u8::from(*on)]);
    }
    for (id, sha) in &cache.trust {
        w.push(Kind::Trust, id, "", sha.as_bytes());
    }
    BootPacket::parse(w.finish(0)).unwrap_or_default()
}

/// `(server, session)` of an encoded session tab key (`<server>\n/server/<b64>/session/<id>`).
pub fn session_of(tab_key: &str) -> Option<(&str, &str)> {
    let (server, href) = tab_key.split_once('\n')?;
    Some((server, href.rsplit_once("/session/")?.1))
}

/// Streams a persisted `"tabs.recent"` JSON object extracting its `"key"` (required string) and
/// optional `"routeSessionId"` string without allocating a `serde_json::Value` DOM.
pub(crate) fn parse_recent_tab(raw: &str) -> Option<(String, Option<String>)> {
    use std::borrow::Cow;
    use std::fmt;
    use serde::de::{self, Deserialize, Deserializer, MapAccess, SeqAccess, Visitor};

    struct StrictIgnored;
    impl<'de> Deserialize<'de> for StrictIgnored {
        fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
            struct V;
            impl<'de> Visitor<'de> for V {
                type Value = StrictIgnored;
                fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                    f.write_str("any JSON")
                }
                fn visit_unit<E: de::Error>(self) -> Result<Self::Value, E> { Ok(StrictIgnored) }
                fn visit_none<E: de::Error>(self) -> Result<Self::Value, E> { Ok(StrictIgnored) }
                fn visit_bool<E: de::Error>(self, _: bool) -> Result<Self::Value, E> { Ok(StrictIgnored) }
                fn visit_i64<E: de::Error>(self, _: i64) -> Result<Self::Value, E> { Ok(StrictIgnored) }
                fn visit_u64<E: de::Error>(self, _: u64) -> Result<Self::Value, E> { Ok(StrictIgnored) }
                fn visit_f64<E: de::Error>(self, _: f64) -> Result<Self::Value, E> { Ok(StrictIgnored) }
                fn visit_str<E: de::Error>(self, _: &str) -> Result<Self::Value, E> { Ok(StrictIgnored) }
                fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<Self::Value, A::Error> {
                    while seq.next_element::<StrictIgnored>()?.is_some() {}
                    Ok(StrictIgnored)
                }
                fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Self::Value, A::Error> {
                    while map.next_entry::<StrictIgnored, StrictIgnored>()?.is_some() {}
                    Ok(StrictIgnored)
                }
            }
            d.deserialize_any(V)
        }
    }

    struct KeyStr<'a>(Cow<'a, str>);
    impl<'de> Deserialize<'de> for KeyStr<'de> {
        fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
            struct V;
            impl<'de> Visitor<'de> for V {
                type Value = KeyStr<'de>;
                fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                    f.write_str("a string key")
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

    struct StrictString(Option<String>);
    impl<'de> Deserialize<'de> for StrictString {
        fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
            struct V;
            impl<'de> Visitor<'de> for V {
                type Value = StrictString;
                fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                    f.write_str("any JSON")
                }
                fn visit_unit<E: de::Error>(self) -> Result<Self::Value, E> { Ok(StrictString(None)) }
                fn visit_none<E: de::Error>(self) -> Result<Self::Value, E> { Ok(StrictString(None)) }
                fn visit_bool<E: de::Error>(self, _: bool) -> Result<Self::Value, E> { Ok(StrictString(None)) }
                fn visit_i64<E: de::Error>(self, _: i64) -> Result<Self::Value, E> { Ok(StrictString(None)) }
                fn visit_u64<E: de::Error>(self, _: u64) -> Result<Self::Value, E> { Ok(StrictString(None)) }
                fn visit_f64<E: de::Error>(self, _: f64) -> Result<Self::Value, E> { Ok(StrictString(None)) }
                fn visit_str<E: de::Error>(self, v: &str) -> Result<Self::Value, E> {
                    Ok(StrictString(Some(v.to_owned())))
                }
                fn visit_string<E: de::Error>(self, v: String) -> Result<Self::Value, E> {
                    Ok(StrictString(Some(v)))
                }
                fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<Self::Value, A::Error> {
                    while seq.next_element::<StrictIgnored>()?.is_some() {}
                    Ok(StrictString(None))
                }
                fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Self::Value, A::Error> {
                    while map.next_entry::<StrictIgnored, StrictIgnored>()?.is_some() {}
                    Ok(StrictString(None))
                }
            }
            d.deserialize_any(V)
        }
    }

    struct RootV;
    impl<'de> Visitor<'de> for RootV {
        type Value = Option<(String, Option<String>)>;
        fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
            f.write_str("any JSON")
        }
        fn visit_unit<E: de::Error>(self) -> Result<Self::Value, E> { Ok(None) }
        fn visit_none<E: de::Error>(self) -> Result<Self::Value, E> { Ok(None) }
        fn visit_bool<E: de::Error>(self, _: bool) -> Result<Self::Value, E> { Ok(None) }
        fn visit_i64<E: de::Error>(self, _: i64) -> Result<Self::Value, E> { Ok(None) }
        fn visit_u64<E: de::Error>(self, _: u64) -> Result<Self::Value, E> { Ok(None) }
        fn visit_f64<E: de::Error>(self, _: f64) -> Result<Self::Value, E> { Ok(None) }
        fn visit_str<E: de::Error>(self, _: &str) -> Result<Self::Value, E> { Ok(None) }
        fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<Self::Value, A::Error> {
            while seq.next_element::<StrictIgnored>()?.is_some() {}
            Ok(None)
        }
        fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Self::Value, A::Error> {
            let mut key = None;
            let mut route_session_id = None;
            while let Some(KeyStr(k)) = map.next_key::<KeyStr<'de>>()? {
                match &*k {
                    "key" => key = map.next_value::<StrictString>()?.0,
                    "routeSessionId" => route_session_id = map.next_value::<StrictString>()?.0,
                    _ => {
                        map.next_value::<StrictIgnored>()?;
                    }
                }
            }
            Ok(key.map(|k| (k, route_session_id)))
        }
    }

    let mut de = serde_json::Deserializer::from_str(raw);
    match de.deserialize_any(RootV) {
        Ok(res) if de.end().is_ok() => res,
        _ => None,
    }
}

/// Streams a persisted `"tabs.recent"` JSON object extracting only its `"key"` string.
pub(crate) fn parse_recent_tab_key(raw: &str) -> Option<String> {
    parse_recent_tab(raw).map(|(k, _)| k)
}
