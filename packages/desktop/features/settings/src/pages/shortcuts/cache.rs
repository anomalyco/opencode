//! Cached, pre-sorted shortcut entry table for Settings › Shortcuts.
//!
//! Keeps a single-slot thread-local cache keyed on
//! `(instance_id, overrides::version(), commands_catalog_version(), locale)` when the host
//! publishes a non-zero catalog version (with digest reuse across unrelated contribution bumps) so
//! typing in the filter, toggling capture on a row, or revealing a search result never clones
//! `commands_catalog()`, re-sorts the table, or reformats labels. Cleared on thread rest.

use std::cell::{Cell, RefCell};
use std::collections::HashSet;
use std::hash::{DefaultHasher, Hash, Hasher};
use std::rc::Rc;
use std::sync::atomic::{AtomicU64, Ordering};

use opencode_ui::keymap::{Bind, Section, all, overrides, sequence};
use rune::{Chord, KeyBindings, KeyPlatform, KeySequence, Keybind};

use super::conflicts::bindings_equal;
use crate::host::{CommandItem, SettingsHost};

/// Monotonic per-`State` identifier so dropped-and-reallocated hosts at the same address (ABA)
/// never alias cached shortcut entries in [`ENTRIES_CACHE`].
pub(super) struct InstanceId(u64);

impl InstanceId {
    #[inline]
    pub(super) fn get(&self) -> u64 {
        self.0
    }
}

impl Default for InstanceId {
    fn default() -> Self {
        static NEXT: AtomicU64 = AtomicU64::new(1);
        Self(NEXT.fetch_add(1, Ordering::Relaxed))
    }
}

pub(crate) struct Entry {
    pub(crate) id: String,
    pub(crate) title: String,
    pub(super) section: Section,
    /// Ordered alternative bindings (`KeyBindings`); the first sequence is what the row displays.
    pub(super) bindings: KeyBindings,
    /// Canonical default bindings before user overrides on the current platform.
    pub(super) default_bindings: KeyBindings,
    /// Preformatted localized display labels matching `bindings.sequences()` in order.
    pub(crate) labels: Box<[Box<str>]>,
    /// Tooltip listing all distinct alternative labels when more than one is bound.
    pub(super) all_labels_tooltip: Option<Box<str>>,
    /// Whether `bindings` differs from `default_bindings` on the current platform.
    pub(super) modified: bool,
}

impl Entry {
    pub(super) fn first(&self) -> &[Chord] {
        self.bindings.first().map_or(&[], KeySequence::chords)
    }

    pub(super) fn first_label(&self) -> &str {
        self.labels.first().map_or("", Box::as_ref)
    }
}

fn format_labels(bindings: &KeyBindings) -> Box<[Box<str>]> {
    bindings.sequences().iter().map(|seq| sequence::label(seq.chords()).into_boxed_str()).collect()
}

fn all_labels_tooltip(labels: &[Box<str>]) -> Option<Box<str>> {
    let mut unique: Vec<&str> = Vec::new();
    for item in labels {
        let s = item.as_ref();
        if !s.is_empty() && !unique.contains(&s) {
            unique.push(s);
        }
    }
    (unique.len() > 1).then(|| unique.join(", ").into_boxed_str())
}

/// Hidden catalog command with an un-overridden default binding, retained for conflict checks.
pub(super) struct HiddenEntry {
    pub(super) id: &'static str,
    pub(super) title: String,
    pub(super) bindings: KeyBindings,
}

#[derive(Clone)]
pub(crate) struct CachedEntries {
    instance_id: u64,
    pub(super) overrides_ver: u64,
    catalog_ver: u64,
    pub(super) catalog_digest: u64,
    pub(super) locale: &'static str,
    /// All shortcut entries sorted by `(section_index, compare_names(title), id)`.
    pub(crate) entries: Rc<[Entry]>,
    /// Hidden catalog commands with un-overridden default bindings, kept for conflict checks.
    pub(super) hidden: Rc<[HiddenEntry]>,
    /// Contiguous `(start, end)` slice in `entries` for each `Section::ALL` index.
    pub(super) sections: [(usize, usize); 6],
    /// Whether at least one listed entry differs from its default binding.
    pub(super) any_modified: bool,
}

thread_local! {
    static ENTRIES_CACHE: RefCell<Option<CachedEntries>> = const { RefCell::new(None) };
    static REST_REGISTERED: Cell<bool> = const { Cell::new(false) };
}

fn clear_on_rest() {
    ENTRIES_CACHE
        .try_with(|c| {
            if let Ok(mut g) = c.try_borrow_mut() {
                *g = None;
            }
        })
        .ok();
}

#[inline]
fn ensure_rest_hook() {
    REST_REGISTERED
        .try_with(|registered| {
            if !registered.replace(true) {
                rune::register_thread_rest_hook(clear_on_rest);
            }
        })
        .ok();
}

pub(super) fn section_index(section: Section) -> usize {
    match section {
        Section::General => 0,
        Section::Session => 1,
        Section::Navigation => 2,
        Section::Models => 3,
        Section::Terminal => 4,
        Section::Prompt => 5,
    }
}

pub(super) fn keybind_bindings(kb: &Keybind) -> KeyBindings {
    KeyBindings::from_sequences(
        kb.chords().iter().copied().map(KeySequence::single).collect::<Vec<_>>(),
    )
}

pub(super) fn has_default_binding(c: &CommandItem) -> bool {
    match c.keybind.as_ref() {
        Some(kb) => !kb.chords().is_empty(),
        None => c.chord.is_some(),
    }
}

fn catalog_default_bindings(c: &CommandItem) -> KeyBindings {
    c.keybind
        .as_ref()
        .map(keybind_bindings)
        .or_else(|| c.chord.map(KeyBindings::from))
        .unwrap_or_default()
}

/// Canonical default [`KeyBindings`] for command `id` on the current platform, if known.
pub(super) fn default_bindings_for(s: &dyn SettingsHost, id: &str) -> Option<KeyBindings> {
    if let Some(bind) = Bind::by_id(id) {
        return Some(keybind_bindings(bind.default_keybind()));
    }
    let cached = cached_entries(s);
    if let Some(entry) = cached.entries.iter().find(|e| e.id == id) {
        return Some(entry.default_bindings.clone());
    }
    s.commands_catalog().into_iter().find(|c| c.id == id).map(|c| catalog_default_bindings(&c))
}

/// `groupFor`: a command without a section of its own goes by its id's prefix.
fn group_for(id: &str) -> Section {
    let starts = |p: &[&str]| p.iter().any(|x| id.starts_with(x));
    if starts(&["model.", "agent.", "mcp."]) {
        Section::Models
    } else if starts(&["file.", "fileTree."]) {
        Section::Navigation
    } else if starts(&["prompt."]) {
        Section::Prompt
    } else if starts(&["terminal."]) {
        Section::Terminal
    } else if starts(&["session.", "message.", "permissions.", "steps.", "review."]) {
        Section::Session
    } else {
        Section::General
    }
}

fn hash_catalog(catalog: &[CommandItem]) -> u64 {
    let mut h = DefaultHasher::new();
    catalog.len().hash(&mut h);
    for c in catalog {
        (
            c.id,
            c.title.as_str(),
            c.section.map(section_index),
            c.chord,
            c.keybind.as_ref().map(Keybind::chords),
            c.has_keys,
            c.follows,
            c.hidden,
        )
            .hash(&mut h);
    }
    h.finish()
}

fn make_entry(
    id: String,
    title: String,
    section: Section,
    default_bindings: KeyBindings,
    stored: Option<KeyBindings>,
    platform: KeyPlatform,
) -> Entry {
    let (bindings, modified) = match stored {
        Some(kb) => {
            let modified = !bindings_equal(&kb, &default_bindings, platform);
            (kb, modified)
        }
        None => (default_bindings.clone(), false),
    };
    let labels = format_labels(&bindings);
    let all_labels_tooltip = all_labels_tooltip(&labels);
    Entry { id, title, section, bindings, default_bindings, labels, all_labels_tooltip, modified }
}

pub(crate) fn cached_entries(s: &dyn SettingsHost) -> CachedEntries {
    ensure_rest_hook();
    let instance_id = s.settings_pages().shortcuts.instance_id.get();
    let overrides_ver = overrides::version();
    let catalog_ver = s.commands_catalog_version();
    let locale = opencode_i18n::locale().id();
    // `SettingsHost::commands_catalog_version` defaults to 0 when unimplemented; only skip
    // `commands_catalog()` when a host publishes a non-zero version (`App`'s epoch starts at 1).
    if catalog_ver != 0
        && let Some(hit) = ENTRIES_CACHE.with_borrow(|slot| {
            slot.as_ref()
                .filter(|c| {
                    c.instance_id == instance_id
                        && c.overrides_ver == overrides_ver
                        && c.catalog_ver == catalog_ver
                        && c.locale == locale
                })
                .cloned()
        })
    {
        return hit;
    }
    let catalog = s.commands_catalog();
    let catalog_digest = hash_catalog(&catalog);
    if let Some(reused) = ENTRIES_CACHE.with_borrow_mut(|slot| {
        let cached = slot.as_mut()?;
        if cached.overrides_ver == overrides_ver
            && cached.catalog_digest == catalog_digest
            && cached.locale == locale
        {
            cached.instance_id = instance_id;
            cached.catalog_ver = catalog_ver;
            return Some(cached.clone());
        }
        None
    }) {
        return reused;
    }
    let platform = KeyPlatform::current();
    let mut seen: HashSet<&'static str> = HashSet::new();
    let mut out: Vec<Entry> = all()
        .iter()
        .filter(|b| b.listed)
        .map(|b| {
            seen.insert(b.id);
            let default_bindings = keybind_bindings(b.bind.default_keybind());
            make_entry(b.id.to_owned(), b.title(), b.section, default_bindings, overrides::bindings(b.id), platform)
        })
        .collect();
    let mut hidden: Vec<HiddenEntry> = Vec::new();
    for c in catalog {
        if c.has_keys || seen.contains(c.id) {
            continue;
        }
        let stored = overrides::bindings(c.id);
        // Keep upstream catalog parity: `follows` commands stay hidden unless overridden by the user.
        if c.follows.is_some() && stored.is_none() {
            continue;
        }
        if c.hidden {
            if !has_default_binding(&c) {
                continue;
            }
            if stored.is_none() {
                seen.insert(c.id);
                if Bind::by_id(c.id).is_none() {
                    let bindings = catalog_default_bindings(&c);
                    hidden.push(HiddenEntry { id: c.id, title: c.title, bindings });
                }
                continue;
            }
        }
        seen.insert(c.id);
        let default_bindings = catalog_default_bindings(&c);
        let section = c.section.unwrap_or_else(|| group_for(c.id));
        out.push(make_entry(c.id.to_owned(), c.title, section, default_bindings, stored, platform));
    }
    out.sort_unstable_by(|a, b| {
        section_index(a.section)
            .cmp(&section_index(b.section))
            .then_with(|| rune::text::compare_names(&a.title, &b.title))
            .then_with(|| a.id.cmp(&b.id))
    });
    let mut sections = [(0usize, 0usize); 6];
    let mut start = 0usize;
    for (idx, slot) in sections.iter_mut().enumerate() {
        let mut end = start;
        while end < out.len() && section_index(out[end].section) == idx {
            end += 1;
        }
        *slot = (start, end);
        start = end;
    }
    let any_modified = out.iter().any(|e| e.modified);
    let built = CachedEntries {
        instance_id,
        overrides_ver,
        catalog_ver,
        catalog_digest,
        locale,
        entries: Rc::from(out),
        hidden: Rc::from(hidden),
        sections,
        any_modified,
    };
    ENTRIES_CACHE.with_borrow_mut(|slot| *slot = Some(built.clone()));
    built
}
