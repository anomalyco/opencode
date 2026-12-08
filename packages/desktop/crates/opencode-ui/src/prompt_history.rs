//! ↑ and ↓ in the composer recall sent prompts (`p254`), matching OpenCode Desktop's
//! `composer/editor/interaction.ts` (`navigateHistory`).
//!
//! - Up to 200 prompts newest-first, kept apart for normal vs shell mode (`MAX_HISTORY`).
//! - Bounded by explicit in-memory byte budgets ([`MAX_NORMAL_BYTES`], [`MAX_SHELL_BYTES`], and
//!   [`MAX_ENTRY_BYTES`]) so 200 normal prompts stay untouched while heavy paste sessions cannot
//!   pin tens of megabytes in `PROMPTS` and `opencode-storage::Cache`. Official Desktop
//!   (`packages/app/src/composer/history/entry.ts:12`) caps only by count (`MAX_HISTORY = 200`;
//!   `MAX_RECENT_HISTORY = 100` applies to attachment entries only) with no byte cap; Rune adds
//!   FIFO byte eviction to prevent unbounded RAM and cache growth.
//! - ↑ starts only on an empty composer with the caret at 0. Once a recalled prompt is showing,
//!   ↑ and ↓ step while the caret sits at 0 or at the end; anywhere else the arrow moves the caret.
//! - Both ↑ and ↓ place the caret at the end, and ↓ past the newest restores the earlier draft.
//! - Editing recalled text, switching scope/session, or toggling shell mode ends the walk.

use std::fmt;
use std::num::NonZeroU64;
use std::ops::Range;

use rune::{Key, KeyEvent, Mark, MarkRange, TextEdit};
use serde::de::{DeserializeSeed, IgnoredAny, MapAccess, SeqAccess, Visitor};
use serde::ser::{SerializeMap, SerializeSeq};
use serde::{Deserialize, Deserializer, Serialize, Serializer};
use serde_json::{Value, json};

/// `MAX_HISTORY` (`packages/app/src/composer/history/entry.ts:12`). Official caps only by count
/// (`MAX_RECENT_HISTORY = 100` for attachment entries only), with no byte budget.
const MAX: usize = 200;

/// In-memory byte budget for normal composer prompt history (`2 MiB`, raw UTF-8 + pill overhead).
/// Combined with [`MAX_SHELL_BYTES`] (`3 MiB` raw total), typical serialized JSON stays comfortably
/// below `opencode-storage`'s `4 MiB` `MAX_SEED_DOC_BYTES` (note heavy JSON escaping of quotes,
/// backslashes, or control characters can expand serialized output slightly beyond raw byte totals)
/// while keeping 200 normal prompts (~100 KB total) completely untouched.
pub const MAX_NORMAL_BYTES: usize = 2 * 1024 * 1024;

/// In-memory byte budget for shell composer prompt history (`1 MiB`, raw UTF-8 + pill overhead).
pub const MAX_SHELL_BYTES: usize = 1024 * 1024;

/// Maximum byte size retained for any single history entry (`1 MiB`), so the newest prompt is
/// always preserved within both normal and shell list budgets.
pub const MAX_ENTRY_BYTES: usize = 1024 * 1024;

/// Fixed per-pill overhead counted in [`Entry::byte_len`] (covers `Range<usize>` / JSON tuple).
const PILL_OVERHEAD_BYTES: usize = 16;

fn max_bytes_for(shell: bool) -> usize {
    if shell { MAX_SHELL_BYTES } else { MAX_NORMAL_BYTES }
}

fn pill_bytes(id: &str) -> usize {
    id.len().saturating_add(PILL_OVERHEAD_BYTES)
}

fn floor_char_boundary(s: &str, max: usize) -> usize {
    if max >= s.len() {
        return s.len();
    }
    let mut end = max;
    while end > 0 && !s.is_char_boundary(end) {
        end -= 1;
    }
    end
}

/// Deterministic non-zero 64-bit FNV-1a digest of a raw (pre-truncation) [`Entry`]. Used only in
/// memory to distinguish oversized entries sharing an identical 1 MiB prefix during dedup and
/// failed-send [`PromptHistory::remove`] (never serialized).
fn hash_entry(entry: &Entry) -> NonZeroU64 {
    const OFFSET: u64 = 0xcbf2_9ce4_8422_2325;
    const PRIME: u64 = 0x0100_0000_01b3;
    let mut h = OFFSET;
    let mut feed = |bytes: &[u8]| {
        for &b in bytes {
            h ^= u64::from(b);
            h = h.wrapping_mul(PRIME);
        }
    };
    feed(&(entry.text.len() as u64).to_le_bytes());
    feed(entry.text.as_bytes());
    feed(&(entry.pills.len() as u64).to_le_bytes());
    for (range, id) in &entry.pills {
        feed(&(range.start as u64).to_le_bytes());
        feed(&(range.end as u64).to_le_bytes());
        feed(&(id.len() as u64).to_le_bytes());
        feed(id.as_bytes());
    }
    NonZeroU64::new(h).unwrap_or(NonZeroU64::MIN)
}

/// Reserves byte budget for pills fitting inside the capped text prefix before cutting `text` on a
/// UTF-8 char boundary, returning `(text_cut, pill_used)`. Calls `visit` once per pill in order
/// with `true` when that pill fits.
fn plan_entry_cap(text: &str, pills: &[(Range<usize>, String)], mut visit: impl FnMut(bool)) -> usize {
    let mut pill_used = 0usize;
    let mut max_kept_end = 0usize;
    for (r, id) in pills {
        let next_pill = pill_used.saturating_add(pill_bytes(id));
        let next_end = max_kept_end.max(r.end);
        let fits = next_pill <= MAX_ENTRY_BYTES
            && r.end <= text.len()
            && next_end <= floor_char_boundary(text, MAX_ENTRY_BYTES - next_pill);
        if fits {
            pill_used = next_pill;
            max_kept_end = next_end;
        }
        visit(fits);
    }
    floor_char_boundary(text, MAX_ENTRY_BYTES - pill_used)
}

fn cap_entry_tracked(mut entry: Entry) -> (Entry, bool) {
    if entry.byte_len() <= MAX_ENTRY_BYTES {
        return (entry, false);
    }
    let before_pills = entry.pills.len();
    let mut pill_used = 0usize;
    let mut max_kept_end = 0usize;
    let text_ref = &entry.text;
    entry.pills.retain(|(r, id)| {
        let next_pill = pill_used.saturating_add(pill_bytes(id));
        let next_end = max_kept_end.max(r.end);
        let fits = next_pill <= MAX_ENTRY_BYTES
            && r.end <= text_ref.len()
            && next_end <= floor_char_boundary(text_ref, MAX_ENTRY_BYTES - next_pill);
        if fits {
            pill_used = next_pill;
            max_kept_end = next_end;
        }
        fits
    });
    let mut trimmed = entry.pills.len() != before_pills;
    if trimmed {
        entry.pills.shrink_to_fit();
    }
    let cut = floor_char_boundary(&entry.text, MAX_ENTRY_BYTES - pill_used);
    if cut < entry.text.len() {
        entry.text.truncate(cut);
        entry.text.shrink_to_fit();
        trimmed = true;
    }
    (entry, trimmed)
}

/// Compares a stored (already capped) history entry + optional full pre-truncation hash against a
/// raw composer entry without cloning oversized text during failed-send [`PromptHistory::remove`].
fn entry_matches(stored: &Entry, stored_hash: Option<NonZeroU64>, raw: &Entry, raw_hash: Option<NonZeroU64>) -> bool {
    let Some(rh) = raw_hash else {
        return stored_hash.is_none() && stored == raw;
    };
    if stored_hash != Some(rh) {
        return false;
    }
    let mut stored_iter = stored.pills.iter();
    let mut raw_iter = raw.pills.iter();
    let mut pills_match = true;
    let cut = plan_entry_cap(&raw.text, &raw.pills, |keep| {
        let raw_pill = raw_iter.next();
        if keep && pills_match {
            pills_match = stored_iter.next() == raw_pill;
        }
    });
    pills_match && stored_iter.next().is_none() && stored.text == raw.text[..cut]
}

/// Newest-first history entries paired with lockstep in-memory full hashes for truncated entries.
#[derive(Clone, Debug, Default)]
struct HistoryList {
    entries: Vec<Entry>,
    /// Pre-truncation 64-bit digest for entries truncated during this session (`None` when
    /// untruncated or hydrated from disk). Never serialized.
    full_hashes: Vec<Option<NonZeroU64>>,
}

impl HistoryList {
    fn from_entries(entries: Vec<Entry>) -> Self {
        let full_hashes = vec![None; entries.len()];
        Self { entries, full_hashes }
    }

    fn is_duplicate_head(&self, entry: &Entry, full_hash: Option<NonZeroU64>) -> bool {
        self.entries.first() == Some(entry) && self.full_hashes.first().copied().flatten() == full_hash
    }

    fn push_front_trimmed(&mut self, entry: Entry, full_hash: Option<NonZeroU64>, max_bytes: usize) {
        self.entries.insert(0, entry);
        self.full_hashes.insert(0, full_hash);
        self.entries.truncate(MAX);
        let mut used = 0usize;
        let mut keep = 0usize;
        for item in &self.entries {
            let size = item.byte_len();
            if keep > 0 && used.saturating_add(size) > max_bytes {
                break;
            }
            used = used.saturating_add(size);
            keep += 1;
        }
        self.entries.truncate(keep);
        self.full_hashes.truncate(keep);
        if self.entries.capacity() > self.entries.len().saturating_mul(2).max(16) {
            self.entries.shrink_to_fit();
            self.full_hashes.shrink_to_fit();
        }
    }

    fn remove_matching(&mut self, raw: &Entry) -> bool {
        let raw_hash = (raw.byte_len() > MAX_ENTRY_BYTES).then(|| hash_entry(raw));
        let before = self.entries.len();
        let mut write = 0usize;
        for read in 0..before {
            if !entry_matches(&self.entries[read], self.full_hashes[read], raw, raw_hash) {
                if write != read {
                    self.entries.swap(write, read);
                    self.full_hashes.swap(write, read);
                }
                write += 1;
            }
        }
        self.entries.truncate(write);
        self.full_hashes.truncate(write);
        write != before
    }
}

/// A prompt as typed: its text and its `@` pills (byte range, id).
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Entry {
    pub text: String,
    pub pills: Vec<(Range<usize>, String)>,
}

impl Entry {
    pub fn of(edit: &TextEdit) -> Entry {
        Entry {
            text: edit.text.clone(),
            pills: edit.pills().map(|(r, id)| (r, id.to_owned())).collect(),
        }
    }

    /// Accounted byte size used by the history byte budget (deterministic across 32/64-bit).
    pub fn byte_len(&self) -> usize {
        self.pills.iter().fold(self.text.len(), |acc, (_, id)| acc.saturating_add(pill_bytes(id)))
    }

    pub fn put(&self, edit: &mut TextEdit, caret: usize) {
        edit.replace_text(self.text.clone());
        edit.set_marks(
            self.pills
                .iter()
                .map(|(r, id)| MarkRange::new(r.clone(), Mark::Pill(id.clone())))
                .collect(),
        );
        edit.set_caret(caret);
    }

    pub fn json(&self) -> Value {
        json!({
            "text": self.text,
            "pills": self.pills.iter().map(|(r, id)| json!([r.start, r.end, id])).collect::<Vec<_>>(),
        })
    }

    pub fn from_json(v: &Value) -> Option<Entry> {
        let text = v["text"].as_str()?.to_owned();
        let pills = v["pills"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|p| {
                let (s, e) = (p[0].as_u64()? as usize, p[1].as_u64()? as usize);
                (s < e && e <= text.len() && text.is_char_boundary(s) && text.is_char_boundary(e))
                    .then(|| (s..e, p[2].as_str().unwrap_or_default().to_owned()))
            })
            .collect();
        Some(Entry { text, pills })
    }
}

/// Zero-DOM borrowed serializers matching [`Entry::json`] / [`PromptHistory::to_json`] wire format.
struct PillSliceWire<'a>(&'a [(Range<usize>, String)]);

impl Serialize for PillSliceWire<'_> {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let mut seq = serializer.serialize_seq(Some(self.0.len()))?;
        for (range, id) in self.0 {
            seq.serialize_element(&(range.start, range.end, id.as_str()))?;
        }
        seq.end()
    }
}

struct EntryWire<'a>(&'a Entry);

impl Serialize for EntryWire<'_> {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let mut map = serializer.serialize_map(Some(2))?;
        map.serialize_entry("text", self.0.text.as_str())?;
        map.serialize_entry("pills", &PillSliceWire(&self.0.pills))?;
        map.end()
    }
}

struct EntrySliceWire<'a>(&'a [Entry]);

impl Serialize for EntrySliceWire<'_> {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let mut seq = serializer.serialize_seq(Some(self.0.len()))?;
        for entry in self.0 {
            seq.serialize_element(&EntryWire(entry))?;
        }
        seq.end()
    }
}

#[derive(Deserialize)]
struct WireEntry {
    text: String,
    #[serde(default)]
    pills: Vec<(u64, u64, Option<String>)>,
}

impl WireEntry {
    fn into_entry(self) -> Entry {
        let text = self.text;
        let pills = self
            .pills
            .into_iter()
            .filter_map(|(s, e, id)| {
                let (s, e) = (usize::try_from(s).ok()?, usize::try_from(e).ok()?);
                (s < e && e <= text.len() && text.is_char_boundary(s) && text.is_char_boundary(e))
                    .then(|| (s..e, id.unwrap_or_default()))
            })
            .collect();
        Entry { text, pills }
    }
}

struct CappedListSeed {
    max_bytes: usize,
}

impl<'de> DeserializeSeed<'de> for CappedListSeed {
    type Value = (Vec<Entry>, bool);

    fn deserialize<D: Deserializer<'de>>(self, deserializer: D) -> Result<Self::Value, D::Error> {
        struct ListVisitor(usize);

        impl<'de> Visitor<'de> for ListVisitor {
            type Value = (Vec<Entry>, bool);

            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("a prompt history array")
            }

            fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<Self::Value, A::Error> {
                let mut list = Vec::new();
                let mut used = 0usize;
                let mut trimmed = false;
                let mut full = false;
                loop {
                    if full {
                        if seq.next_element::<IgnoredAny>()?.is_none() {
                            break;
                        }
                        trimmed = true;
                        continue;
                    }
                    let Some(raw) = seq.next_element::<WireEntry>()? else {
                        break;
                    };
                    let (entry, entry_trimmed) = cap_entry_tracked(raw.into_entry());
                    trimmed |= entry_trimmed;
                    let size = entry.byte_len();
                    if !list.is_empty() && used.saturating_add(size) > self.0 {
                        full = true;
                        trimmed = true;
                        continue;
                    }
                    used = used.saturating_add(size);
                    list.push(entry);
                    // Short-circuit immediately after #MAX so element #201+ skips via `IgnoredAny`
                    // without allocating a `WireEntry` (while keeping `trimmed = false` at exact MAX).
                    if list.len() >= MAX {
                        full = true;
                    }
                }
                Ok((list, trimmed))
            }
        }

        deserializer.deserialize_seq(ListVisitor(self.max_bytes))
    }
}

struct RawHistory {
    normal: Vec<Entry>,
    shell: Vec<Entry>,
    trimmed: bool,
}

impl<'de> Deserialize<'de> for RawHistory {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct HistoryVisitor;

        impl<'de> Visitor<'de> for HistoryVisitor {
            type Value = RawHistory;

            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("a prompt history object")
            }

            fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Self::Value, A::Error> {
                let mut normal = Vec::new();
                let mut shell = Vec::new();
                let mut trimmed = false;
                while let Some(key) = map.next_key::<&str>()? {
                    match key {
                        "normal" => {
                            let (list, was_trimmed) = map.next_value_seed(CappedListSeed { max_bytes: MAX_NORMAL_BYTES })?;
                            normal = list;
                            trimmed |= was_trimmed;
                        }
                        "shell" => {
                            let (list, was_trimmed) = map.next_value_seed(CappedListSeed { max_bytes: MAX_SHELL_BYTES })?;
                            shell = list;
                            trimmed |= was_trimmed;
                        }
                        _ => {
                            let _ = map.next_value::<IgnoredAny>()?;
                        }
                    }
                }
                Ok(RawHistory { normal, shell, trimmed })
            }
        }

        deserializer.deserialize_map(HistoryVisitor)
    }
}

/// Where ↑ and ↓ are in the sent prompts, as Desktop's composer machine keeps it
/// (`composer/suggestions/machine.ts`, its `browsing` popover). A host without events of its
/// own sees the walk end when the shown text, the scope or the mode changed under it.
#[derive(Clone, Debug)]
enum Recall<Scope> {
    Idle,
    Browsing {
        index: usize,
        draft: Entry,
        caret: usize,
        shown: String,
        scope: Scope,
        shell: bool,
    },
}

/// Whether ↑ (`up`) or ↓ steps through history with the caret at `caret` in `len` bytes
/// (`canNavigateHistory`): while browsing, at either end; otherwise ↑ only on an empty draft,
/// and ↓ at its end.
pub fn can_step(up: bool, len: usize, caret: usize, browsing: bool) -> bool {
    let at = caret.min(len);
    if browsing {
        return at == 0 || at == len;
    }
    if up { at == 0 && len == 0 } else { at == len }
}

/// Shared prompt-recall store parameterized by page/session scope (`String` by default).
#[derive(Clone, Debug)]
pub struct PromptHistory<Scope = String> {
    normal: HistoryList,
    shell: HistoryList,
    recall: Recall<Scope>,
}

impl<Scope> Default for PromptHistory<Scope> {
    fn default() -> Self {
        Self {
            normal: HistoryList::default(),
            shell: HistoryList::default(),
            recall: Recall::Idle,
        }
    }
}

impl<Scope: Clone + PartialEq> PromptHistory<Scope> {
    pub fn from_json(v: &Value) -> Self {
        Self::from_json_trimmed(v).0
    }

    fn from_json_trimmed(v: &Value) -> (Self, bool) {
        let mut trimmed = false;
        let mut parse_list = |k: &str, max_bytes: usize| -> HistoryList {
            let mut list = Vec::new();
            let mut used = 0usize;
            for item in v[k].as_array().into_iter().flatten() {
                let Some(raw) = Entry::from_json(item) else { continue };
                if list.len() >= MAX {
                    trimmed = true;
                    break;
                }
                let (entry, entry_trimmed) = cap_entry_tracked(raw);
                trimmed |= entry_trimmed;
                let size = entry.byte_len();
                if !list.is_empty() && used.saturating_add(size) > max_bytes {
                    trimmed = true;
                    break;
                }
                used = used.saturating_add(size);
                list.push(entry);
            }
            HistoryList::from_entries(list)
        };
        let normal = parse_list("normal", MAX_NORMAL_BYTES);
        let shell = parse_list("shell", MAX_SHELL_BYTES);
        (Self { normal, shell, recall: Recall::Idle }, trimmed)
    }

    /// Parses serialized history JSON directly without allocating an intermediate `Value` DOM tree,
    /// enforcing count and byte budgets and skipping overflow entries with zero heap allocation.
    /// Returns `(history, trimmed)` where `trimmed` is `true` when any entry was capped or dropped.
    pub fn from_json_str(raw: &str) -> (Self, bool) {
        if let Ok(parsed) = serde_json::from_str::<RawHistory>(raw) {
            return (
                Self {
                    normal: HistoryList::from_entries(parsed.normal),
                    shell: HistoryList::from_entries(parsed.shell),
                    recall: Recall::Idle,
                },
                parsed.trimmed,
            );
        }
        match serde_json::from_str::<Value>(raw) {
            Ok(v) => Self::from_json_trimmed(&v),
            Err(_) => (Self::default(), false),
        }
    }

    pub fn to_json(&self) -> Value {
        json!({
            "normal": self.normal.entries.iter().map(Entry::json).collect::<Vec<_>>(),
            "shell": self.shell.entries.iter().map(Entry::json).collect::<Vec<_>>(),
        })
    }

    /// Serializes directly to a JSON string matching [`Self::to_json`] without allocating an
    /// intermediate `serde_json::Value` DOM copy of every stored prompt.
    pub fn to_json_string(&self) -> String {
        #[derive(Serialize)]
        struct Wire<'a> {
            normal: EntrySliceWire<'a>,
            shell: EntrySliceWire<'a>,
        }
        serde_json::to_string(&Wire {
            normal: EntrySliceWire(&self.normal.entries),
            shell: EntrySliceWire(&self.shell.entries),
        })
        .unwrap_or_else(|_| r#"{"normal":[],"shell":[]}"#.to_owned())
    }

    pub fn entries(&self, shell: bool) -> &[Entry] {
        if shell { &self.shell.entries } else { &self.normal.entries }
    }

    /// Records a sent prompt and ends any active walk. Returns `true` when the stored list changed.
    pub fn add(&mut self, entry: Entry, shell: bool) -> bool {
        self.recall = Recall::Idle;
        if entry.text.trim().is_empty() {
            return false;
        }
        let full_hash = (entry.byte_len() > MAX_ENTRY_BYTES).then(|| hash_entry(&entry));
        let (entry, trimmed) = cap_entry_tracked(entry);
        let full_hash = trimmed.then_some(full_hash).flatten();
        if entry.text.trim().is_empty() {
            return false;
        }
        let max_bytes = max_bytes_for(shell);
        let list = if shell { &mut self.shell } else { &mut self.normal };
        if list.is_duplicate_head(&entry, full_hash) {
            return false;
        }
        list.push_front_trimmed(entry, full_hash, max_bytes);
        true
    }

    /// Removes entries matching `entry` (`removeHistoryEntry`, `entry.ts:67-76`), used when a
    /// failed send restores its draft back into the composer. Returns `true` if the list changed.
    pub fn remove(&mut self, entry: &Entry, shell: bool) -> bool {
        let list = if shell { &mut self.shell } else { &mut self.normal };
        let changed = list.remove_matching(entry);
        if changed {
            self.recall = Recall::Idle;
        }
        changed
    }

    /// ↑ or ↓ on the composer: `true` when it recalled or restored a prompt. OpenCode (Rune)
    /// runs this walk in its composer machine; this is for hosts with no machine of their own.
    pub fn step(&mut self, composer: &mut TextEdit, scope: &Scope, shell: bool, up: bool) -> bool {
        if composer.anchor != composer.focus || composer.is_composing() {
            return false;
        }
        if let Recall::Browsing { shown, scope: s, shell: sh, .. } = &self.recall
            && (*shown != composer.text || *sh != shell || s != scope)
        {
            self.recall = Recall::Idle;
        }
        let at = composer.focus.min(composer.text.len());
        let browsing = match &self.recall {
            Recall::Browsing { index, .. } => Some(*index),
            Recall::Idle => None,
        };
        if !can_step(up, composer.text.len(), at, browsing.is_some()) {
            return false;
        }
        let list = if shell { &self.shell.entries } else { &self.normal.entries };
        if up {
            let index = browsing.map_or(0, |i| i + 1);
            let Some(entry) = list.get(index) else { return false };
            let (draft, caret) = match std::mem::replace(&mut self.recall, Recall::Idle) {
                Recall::Browsing { draft, caret, .. } => (draft, caret),
                Recall::Idle => (Entry::of(composer), at),
            };
            entry.put(composer, entry.text.len());
            self.recall = Recall::Browsing { index, draft, caret, shown: composer.text.clone(), scope: scope.clone(), shell };
            return true;
        }
        let Recall::Browsing { index, draft, caret, .. } = std::mem::replace(&mut self.recall, Recall::Idle) else { return false };
        match index.checked_sub(1) {
            Some(newer) => {
                let entry = &list[newer];
                entry.put(composer, entry.text.len());
                self.recall = Recall::Browsing { index: newer, draft, caret, shown: composer.text.clone(), scope: scope.clone(), shell };
            }
            None => draft.put(composer, caret),
        }
        true
    }
}

/// Unmodified ↑ (`Some(true)`) or ↓ (`Some(false)`).
pub fn arrow_up(ev: &KeyEvent) -> Option<bool> {
    if ev.mods.alt || ev.mods.ctrl || ev.mods.cmd || ev.mods.shift {
        return None;
    }
    match ev.key {
        Key::Up => Some(true),
        Key::Down => Some(false),
        _ => None,
    }
}
