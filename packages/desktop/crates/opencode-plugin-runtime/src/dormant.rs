//! Pure contribution-record serialization and the [`Records`] state machine for dormant
//! built-in plugins.

use std::collections::{BTreeMap, VecDeque};

use opencode_plugin_spec as spec;
use rune_psychoscript::JsFn;
use serde::{Deserialize, Serialize};

use crate::contribs::{Contrib, ContribSpecFp, Contribs, decode_spec};
use crate::icons;

/// One recorded contribution: its key (`<plugin>.<id>`), its spec and the names of the functions it
/// handed over (`run`, `enabled`, `when`, ...).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Entry {
    pub key: String,
    pub spec: serde_json::Value,
    pub fns: Vec<String>,
}

/// What a plugin contributed when it last started, and what it was keyed by.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Record {
    /// Its files' hash (`sources::files_hash`).
    pub hash: String,
    /// The interface language its strings were made in.
    pub locale: String,
    /// Its window half's contributions by kind (`commands`, `panels`, ...).
    pub window: BTreeMap<String, Vec<Entry>>,
    /// Its app half's: app menu rows and MCP tools.
    pub app: BTreeMap<String, Vec<Entry>>,
    /// The server event prefixes its window half listened for (`Server:OnEvent`).
    pub events: Vec<String>,
    /// The watched host signals its window half connected to (`Composer.PickerChanged`, ...).
    #[serde(default)]
    pub signals: Vec<String>,
}

#[derive(Default, Serialize, Deserialize)]
struct File {
    version: u32,
    plugins: BTreeMap<String, Record>,
}

#[derive(Serialize)]
struct FileRef<'a> {
    version: u32,
    plugins: &'a BTreeMap<String, Record>,
}

pub const VERSION: u32 = 4;

/// Why a dormant plugin starts: its first use, the next turn after it was asked for, or idle time.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Why {
    Use,
    Near,
    Idle,
}

/// When a dormant plugin starts if nothing uses it first: at its first use only; in idle time (a
/// background duty, or a surface asked something only its VM answers); or at the next turn (a
/// session it draws is near, or a surface shows its part now). It only moves later in the list.
///
/// ```text
/// FirstUse ─ want ▶ Idle ─ want_now / near ▶ Next
/// FirstUse ─────────── want_now / near ───▶ Next
/// ```
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord)]
pub enum Wait {
    #[default]
    FirstUse,
    Idle,
    Next,
}

/// A dormant plugin's side of the host: its record, the server events kept for it, and when it
/// starts unless used first.
#[derive(Default)]
pub struct Asleep {
    pub record: Record,
    /// In a cell: keeping an event for a sleeping plugin shows nothing, so it must not write the
    /// host's tracked state (every region showing a plugin surface would build again for each
    /// text piece of a streaming reply).
    pub events: std::cell::RefCell<VecDeque<(String, String, std::sync::Arc<serde_json::Value>)>>,
    pub wait: Wait,
}

/// The built-ins' recorded contributions, as this window has read and updated them.
#[derive(Default)]
pub enum Records {
    #[default]
    Unread,
    Clean {
        records: BTreeMap<String, Record>,
        /// The database had no records: an older build's file may be in the cache folder.
        old_file: bool,
    },
    Dirty {
        records: BTreeMap<String, Record>,
        /// The database had no records: an older build's file may be in the cache folder.
        old_file: bool,
    },
}

pub enum RecordsEvent {
    Loaded(Option<BTreeMap<String, Record>>),
    Note { id: String, record: Record },
    /// Merges plugin records persisted by another tab/window without overwriting locally noted ids.
    MergeMissing(BTreeMap<String, Record>),
    Save,
}

pub enum RecordsEffect {
    Write { json: String, forget_old_file: bool },
}

/// Bounded approximate heap bytes of one `serde_json::Value`.
pub fn json_value_bytes(root: &serde_json::Value) -> usize {
    const MAX_NODES: usize = 256;
    let mut total = 0usize;
    let mut visited = 0usize;
    let mut stack = vec![root];
    while let Some(v) = stack.pop() {
        visited += 1;
        if visited > MAX_NODES {
            break;
        }
        let room = MAX_NODES.saturating_sub(visited.saturating_add(stack.len()));
        match v {
            serde_json::Value::String(s) => total = total.saturating_add(s.capacity()),
            serde_json::Value::Array(items) => {
                total = total.saturating_add(items.capacity().saturating_mul(std::mem::size_of::<serde_json::Value>()));
                for item in items.iter().take(room) {
                    stack.push(item);
                }
            }
            serde_json::Value::Object(map) => {
                total = total.saturating_add(
                    map.len().saturating_mul(std::mem::size_of::<(String, serde_json::Value)>()),
                );
                for (k, val) in map.iter().take(room) {
                    total = total.saturating_add(k.capacity());
                    stack.push(val);
                }
            }
            serde_json::Value::Null | serde_json::Value::Bool(_) | serde_json::Value::Number(_) => {}
        }
    }
    total
}

impl Entry {
    /// Approximate heap bytes retained by this recorded contribution entry.
    pub fn estimated_bytes(&self) -> usize {
        self.key
            .capacity()
            .saturating_add(json_value_bytes(&self.spec))
            .saturating_add(self.fns.capacity().saturating_mul(std::mem::size_of::<String>()))
            .saturating_add(self.fns.iter().fold(0usize, |a, f| a.saturating_add(f.capacity())))
    }
}

impl Record {
    /// Approximate heap bytes retained by this dormant plugin contribution record.
    pub fn estimated_bytes(&self) -> usize {
        fn map_bytes(map: &BTreeMap<String, Vec<Entry>>) -> usize {
            let mut total = map.len().saturating_mul(std::mem::size_of::<(String, Vec<Entry>)>());
            for (k, entries) in map {
                total = total
                    .saturating_add(k.capacity())
                    .saturating_add(entries.capacity().saturating_mul(std::mem::size_of::<Entry>()));
                for e in entries {
                    total = total.saturating_add(e.estimated_bytes());
                }
            }
            total
        }
        self.hash
            .capacity()
            .saturating_add(self.locale.capacity())
            .saturating_add(map_bytes(&self.window))
            .saturating_add(map_bytes(&self.app))
            .saturating_add(self.events.capacity().saturating_mul(std::mem::size_of::<String>()))
            .saturating_add(self.events.iter().fold(0usize, |a, s| a.saturating_add(s.capacity())))
            .saturating_add(self.signals.capacity().saturating_mul(std::mem::size_of::<String>()))
            .saturating_add(self.signals.iter().fold(0usize, |a, s| a.saturating_add(s.capacity())))
    }
}

impl Asleep {
    /// Approximate heap bytes retained by this sleeping plugin record and buffered events.
    pub fn estimated_bytes(&self) -> usize {
        let mut total = self.record.estimated_bytes();
        if let Ok(events) = self.events.try_borrow() {
            total = total.saturating_add(
                events
                    .capacity()
                    .saturating_mul(std::mem::size_of::<(String, String, std::sync::Arc<serde_json::Value>)>()),
            );
            for (srv, ty, data) in events.iter() {
                total = total
                    .saturating_add(srv.capacity())
                    .saturating_add(ty.capacity())
                    .saturating_add(json_value_bytes(data));
            }
        }
        total
    }
}

impl Records {
    /// Approximate heap bytes retained across all loaded dormant plugin contribution records.
    pub fn estimated_bytes(&self) -> usize {
        let map = match self {
            Self::Unread => return 0,
            Self::Clean { records, .. } | Self::Dirty { records, .. } => records,
        };
        let mut total = map.len().saturating_mul(std::mem::size_of::<(String, Record)>());
        for (id, rec) in map {
            total = total.saturating_add(id.capacity()).saturating_add(rec.estimated_bytes());
        }
        total
    }

    pub fn is_unread(&self) -> bool {
        matches!(self, Self::Unread)
    }

    pub fn is_dirty(&self) -> bool {
        matches!(self, Self::Dirty { .. })
    }

    pub fn get(&self, id: &str) -> Option<&Record> {
        match self {
            Self::Unread => None,
            Self::Clean { records, .. } | Self::Dirty { records, .. } => records.get(id),
        }
    }

    /// Transitions `Unread` to `Clean` with the initial records loaded from storage (no-op once read).
    /// Kept separate from [`Self::step`] so eager callers do not pull the `Note`/`Save` serializer path.
    pub fn load(&mut self, found: Option<BTreeMap<String, Record>>) {
        if matches!(self, Self::Unread) {
            *self = Self::Clean { old_file: found.is_none(), records: found.unwrap_or_default() };
        }
    }

    /// Inserts entries from `other` for plugin ids not already present, preserving `Clean`/`Dirty` state.
    pub fn merge_missing(&mut self, other: BTreeMap<String, Record>) {
        let records = match self {
            Self::Unread => return,
            Self::Clean { records, .. } | Self::Dirty { records, .. } => records,
        };
        for (id, record) in other {
            records.entry(id).or_insert(record);
        }
    }

    pub fn step(&mut self, event: RecordsEvent) -> Option<RecordsEffect> {
        match event {
            RecordsEvent::Loaded(found) => {
                self.load(found);
                None
            }
            RecordsEvent::MergeMissing(other) => {
                self.merge_missing(other);
                None
            }
            RecordsEvent::Note { id, record } => match std::mem::take(self) {
                Self::Clean { mut records, old_file } => {
                    if records.get(&id) != Some(&record) {
                        records.insert(id, record);
                        *self = Self::Dirty { records, old_file };
                    } else {
                        *self = Self::Clean { records, old_file };
                    }
                    None
                }
                Self::Dirty { mut records, old_file } => {
                    if records.get(&id) != Some(&record) {
                        records.insert(id, record);
                    }
                    *self = Self::Dirty { records, old_file };
                    None
                }
                Self::Unread => None,
            },
            RecordsEvent::Save => match std::mem::take(self) {
                Self::Dirty { records, old_file } => {
                    let cap = records
                        .values()
                        .fold(64usize, |acc, r| acc.saturating_add(r.estimated_bytes() / 2))
                        .min(256 * 1024);
                    let mut buf = Vec::with_capacity(cap);
                    match serde_json::to_writer(&mut buf, &FileRef { version: VERSION, plugins: &records })
                        .ok()
                        .and_then(|()| String::from_utf8(buf).ok())
                    {
                        Some(json) => {
                            *self = Self::Clean { records, old_file: false };
                            Some(RecordsEffect::Write { json, forget_old_file: old_file })
                        }
                        None => {
                            *self = Self::Clean { records, old_file };
                            None
                        }
                    }
                }
                state => {
                    *self = state;
                    None
                }
            },
        }
    }
}

/// Parses a serialized contribution records file; returns an empty map on schema mismatch.
pub fn parse_records(text: &str) -> BTreeMap<String, Record> {
    match serde_json::from_str::<File>(text) {
        Ok(f) if f.version == VERSION => f.plugins,
        _ => BTreeMap::new(),
    }
}

macro_rules! kinds {
    ($m:ident) => {
        $m! {
            commands: CommandSpec,
            panels: PanelSpec,
            settings: SettingSpec,
            settings_pages: SettingsPageSpec,
            menu_items: MenuItemSpec,
            menubar_items: MenubarItemSpec,
            link_handlers: LinkHandlerSpec,
            titlebar_items: TitlebarItemSpec,
            composer_pills: ComposerPillSpec,
            code_blocks: CodeBlockSpec,
            code_block_actions: CodeBlockActionSpec,
            slots: SlotSpec,
            themes: ThemeSpec,
            file_viewers: FileViewerSpec,
            server_sources: ServerSourceSpec,
            dialogs: DialogSpec,
            popovers: PopoverSpec,
            mcp_tools: McpToolSpec,
            windows: WindowSpec,
            mention_providers: MentionProviderSpec,
        }
    };
}

struct RawEntry<'a> {
    key: &'static str,
    spec: Result<serde_json::Value, serde_json::Error>,
    fns: &'a BTreeMap<&'static str, JsFn>,
}

#[inline(never)]
fn insert_entries<'a>(
    out: &mut BTreeMap<String, Vec<Entry>>,
    only: &[&str],
    kind: &'static str,
    len: usize,
    next: &mut dyn FnMut() -> Option<RawEntry<'a>>,
) {
    if len == 0 || (!only.is_empty() && !only.contains(&kind)) {
        return;
    }
    let mut items = Vec::with_capacity(len);
    while let Some(raw) = next() {
        let Ok(mut spec) = raw.spec else {
            continue;
        };
        strip_nulls(&mut spec);
        items.push(Entry {
            key: raw.key.to_owned(),
            spec,
            fns: raw.fns.keys().map(|k| (*k).to_owned()).collect(),
        });
    }
    out.insert(kind.to_owned(), items);
}

#[inline(never)]
fn for_each_entry(
    kinds: &BTreeMap<String, Vec<Entry>>,
    kind: &str,
    visit: &mut dyn FnMut(&Entry),
) {
    let Some(entries) = kinds.get(kind) else {
        return;
    };
    for e in entries {
        visit(e);
    }
}

#[inline(never)]
fn intern_key(key: &str) -> &'static str {
    icons::intern(key)
}

/// `contribs`' kinds as record entries (`only`: just those kinds; empty: all).
pub fn record_kinds(contribs: &Contribs, only: &[&str]) -> BTreeMap<String, Vec<Entry>> {
    #[inline(never)]
    fn entries<S: Serialize>(
        out: &mut BTreeMap<String, Vec<Entry>>,
        only: &[&str],
        kind: &'static str,
        list: &[Contrib<S>],
    ) {
        let mut iter = list.iter();
        insert_entries(out, only, kind, list.len(), &mut || {
            iter.next().map(|c| RawEntry { key: c.key, spec: serde_json::to_value(&c.spec), fns: &c.fns })
        });
    }
    let mut out = BTreeMap::new();
    macro_rules! put {
        ($($field:ident: $ty:ident,)*) => {
            $( entries(&mut out, only, stringify!($field), &contribs.$field); )*
        };
    }
    kinds!(put);
    out
}

/// Contributions as a record lists them: their specs, cached fingerprints, and keys, no functions.
pub fn contribs_of(kinds: &BTreeMap<String, Vec<Entry>>) -> Contribs {
    #[inline(never)]
    fn list<S: serde::de::DeserializeOwned + ContribSpecFp>(kinds: &BTreeMap<String, Vec<Entry>>, kind: &str) -> Vec<Contrib<S>> {
        let mut out = Vec::new();
        for_each_entry(kinds, kind, &mut |e| {
            if let Ok(spec) = decode_spec::<S>(&e.spec) {
                let fp = spec.fingerprint();
                out.push(Contrib { spec, fns: Default::default(), key: intern_key(&e.key), fp });
            }
        });
        out
    }
    let mut c = Contribs::default();
    macro_rules! take {
        ($($field:ident: $ty:ident,)*) => {
            $( c.$field = list::<spec::$ty>(kinds, stringify!($field)); )*
        };
    }
    kinds!(take);
    c
}

/// Removes null object fields at any depth in place: a spec's options that are none.
fn strip_nulls(value: &mut serde_json::Value) {
    match value {
        serde_json::Value::Object(map) => {
            map.retain(|_, v| {
                if v.is_null() {
                    return false;
                }
                strip_nulls(v);
                true
            });
        }
        serde_json::Value::Array(items) => {
            for item in items {
                strip_nulls(item);
            }
        }
        serde_json::Value::Null
        | serde_json::Value::Bool(_)
        | serde_json::Value::Number(_)
        | serde_json::Value::String(_) => {}
    }
}
