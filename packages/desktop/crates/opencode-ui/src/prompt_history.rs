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

use std::collections::VecDeque;
use std::num::NonZeroU64;
use std::ops::Range;

use rune::{Key, KeyEvent, Mark, MarkRange, TextEdit};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

mod budget;
mod wire;

pub use self::budget::{MAX_ENTRY_BYTES, MAX_NORMAL_BYTES, MAX_SHELL_BYTES};
use self::budget::{MAX, cap_entry_tracked, entry_matches, hash_entry, max_bytes_for, pill_bytes, try_push_capped};
use self::wire::{EntryDequeWire, RawHistory};

fn valid_pill_range(text: &str, s: usize, e: usize) -> bool {
    s < e && e <= text.len() && text.is_char_boundary(s) && text.is_char_boundary(e)
}

/// Newest-first history entries paired with lockstep in-memory full hashes for truncated entries.
#[derive(Clone, Debug, Default)]
struct HistoryList {
    entries: VecDeque<Entry>,
    /// Pre-truncation 64-bit digest for entries truncated during this session (`None` when
    /// untruncated or hydrated from disk). Never serialized.
    full_hashes: VecDeque<Option<NonZeroU64>>,
}

impl HistoryList {
    fn from_entries(entries: Vec<Entry>) -> Self {
        let full_hashes = VecDeque::from(vec![None; entries.len()]);
        Self { entries: entries.into(), full_hashes }
    }

    fn is_duplicate_head(&self, entry: &Entry, full_hash: Option<NonZeroU64>) -> bool {
        self.entries.front() == Some(entry) && self.full_hashes.front().copied().flatten() == full_hash
    }

    fn push_front_trimmed(&mut self, entry: Entry, full_hash: Option<NonZeroU64>, max_bytes: usize) {
        self.entries.push_front(entry);
        self.full_hashes.push_front(full_hash);
        self.entries.truncate(MAX);
        self.full_hashes.truncate(MAX);
        self.trim_to_budget(max_bytes);
    }

    /// Drops the oldest tail until the retained newest prefix fits `max_bytes`, always keeping
    /// at least the first entry. `full_hashes` is trimmed in lockstep.
    fn trim_to_budget(&mut self, max_bytes: usize) {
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
            let len = self.entries.len();
            self.entries.shrink_to(len);
            self.full_hashes.shrink_to(len);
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
                valid_pill_range(&text, s, e).then(|| (s..e, p[2].as_str().unwrap_or_default().to_owned()))
            })
            .collect();
        Some(Entry { text, pills })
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
                if !try_push_capped(&mut list, &mut used, raw, max_bytes, &mut trimmed) {
                    break;
                }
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
            normal: EntryDequeWire<'a>,
            shell: EntryDequeWire<'a>,
        }
        serde_json::to_string(&Wire {
            normal: EntryDequeWire(&self.normal.entries),
            shell: EntryDequeWire(&self.shell.entries),
        })
        .unwrap_or_else(|_| r#"{"normal":[],"shell":[]}"#.to_owned())
    }

    fn list_mut(&mut self, shell: bool) -> &mut HistoryList {
        if shell { &mut self.shell } else { &mut self.normal }
    }

    pub fn entries(&self, shell: bool) -> &VecDeque<Entry> {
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
        let list = self.list_mut(shell);
        if list.is_duplicate_head(&entry, full_hash) {
            return false;
        }
        list.push_front_trimmed(entry, full_hash, max_bytes_for(shell));
        true
    }

    /// Appends `entries` (newest-first within the batch) as history older than everything stored,
    /// skipping blank texts and texts already in the list, then re-caps count and bytes by
    /// dropping the oldest tail. Returns true when any pushed entry survives the caps.
    pub fn add_older(&mut self, entries: &[Entry], shell: bool) -> bool {
        let list = self.list_mut(shell);
        let mut pushed: Vec<String> = Vec::new();
        for entry in entries {
            if entry.text.trim().is_empty() {
                continue;
            }
            if list.entries.iter().any(|e| e.text == entry.text) {
                continue;
            }
            let full_hash = (entry.byte_len() > MAX_ENTRY_BYTES).then(|| hash_entry(entry));
            let (entry, trimmed) = cap_entry_tracked(entry.clone());
            let full_hash = trimmed.then_some(full_hash).flatten();
            if entry.text.trim().is_empty() {
                continue;
            }
            let text = entry.text.clone();
            list.entries.push_back(entry);
            list.full_hashes.push_back(full_hash);
            pushed.push(text);
        }
        if pushed.is_empty() {
            return false;
        }
        list.entries.truncate(MAX);
        list.full_hashes.truncate(MAX);
        list.trim_to_budget(max_bytes_for(shell));
        list.entries.iter().any(|e| pushed.iter().any(|p| *p == e.text))
    }

    /// Removes entries matching `entry` (`removeHistoryEntry`, `entry.ts:67-76`), used when a
    /// failed send restores its draft back into the composer. Returns `true` if the list changed.
    pub fn remove(&mut self, entry: &Entry, shell: bool) -> bool {
        let changed = self.list_mut(shell).remove_matching(entry);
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

#[cfg(test)]
mod tests {
    use super::*;

    fn entry(text: &str) -> Entry {
        Entry { text: text.to_owned(), pills: Vec::new() }
    }

    fn format_entry(text: &str) -> Entry {
        Entry { text: text.to_owned(), pills: Vec::new() }
    }

    #[test]
    fn add_older_merges_dedupes_and_recaps() {
        let mut h = PromptHistory::<()>::default();
        assert!(h.add(entry("newest local"), false));
        // A batch arrives newest-first; it appends behind the local entry.
        assert!(h.add_older(&[entry("mid server"), entry("old server")], false));
        let texts: Vec<&str> = h.entries(false).iter().map(|e| e.text.as_str()).collect();
        assert_eq!(texts, vec!["newest local", "mid server", "old server"]);
        // Re-delivering the same batch changes nothing.
        assert!(!h.add_older(&[entry("mid server"), entry("old server")], false));
        // Blanks are skipped.
        assert!(!h.add_older(&[entry("   ")], false));
        assert_eq!(h.entries(false).len(), 3);
    }

    #[test]
    fn add_older_dedupes_within_the_batch() {
        let mut h = PromptHistory::<()>::default();
        assert!(h.add_older(&[entry("first"), entry("second"), entry("first")], false));
        let texts: Vec<&str> = h.entries(false).iter().map(|e| e.text.as_str()).collect();
        assert_eq!(texts, vec!["first", "second"]);
    }

    #[test]
    fn add_older_drops_the_oldest_tail_at_the_count_cap() {
        let mut h = PromptHistory::<()>::default();
        for i in 0..MAX - 1 {
            assert!(h.add(format_entry(&format!("local {i}")), false));
        }
        // 199 local + 5 older = 204; the cap keeps the newest 200, evicting the batch tail.
        let batch: Vec<Entry> = (0..5).map(|i| format_entry(&format!("older {i}"))).collect();
        assert!(h.add_older(&batch, false));
        assert_eq!(h.entries(false).len(), MAX);
        let expected = format!("local {}", MAX - 2);
        assert_eq!(h.entries(false).front().map(|e| e.text.as_str()), Some(expected.as_str()));
        assert_eq!(h.entries(false).back().map(|e| e.text.as_str()), Some("older 0"));
        assert!(h.entries(false).iter().any(|e| e.text == "local 0"));
        assert!(!h.entries(false).iter().any(|e| e.text == "older 1" || e.text == "older 4"));
    }

    #[test]
    fn add_older_reports_false_when_a_full_window_swallows_the_batch() {
        let mut h = PromptHistory::<()>::default();
        for i in 0..MAX {
            assert!(h.add(format_entry(&format!("local {i}")), false));
        }
        let snapshot: Vec<String> = h.entries(false).iter().map(|e| e.text.clone()).collect();
        assert!(!h.add_older(&[entry("older a"), entry("older b")], false));
        let after: Vec<String> = h.entries(false).iter().map(|e| e.text.clone()).collect();
        assert_eq!(after, snapshot);
    }

    #[test]
    fn add_older_drops_the_oldest_tail_at_the_byte_budget() {
        let mut h = PromptHistory::<()>::default();
        let base = "x".repeat(MAX_ENTRY_BYTES - 8);
        let batch = [entry(&format!("{base}aaa")), entry(&format!("{base}bbb")), entry(&format!("{base}ccc"))];
        assert!(h.add_older(&batch, false));
        // 3 x 1 MiB exceeds the 2 MiB normal budget; the oldest tail entry is dropped.
        assert_eq!(h.entries(false).len(), 2);
        assert_eq!(h.entries(false).front().map(|e| e.text.ends_with("aaa")), Some(true));
        assert_eq!(h.entries(false).back().map(|e| e.text.ends_with("bbb")), Some(true));
    }
}
