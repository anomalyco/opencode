//! Cached, pre-sorted shortcut entry table for Settings › Shortcuts.
//!
//! Keeps a single-slot thread-local cache keyed on `(overrides::version(), catalog_digest, locale)`
//! so typing in the filter, toggling capture on a row, or revealing a search result never rebuilds
//! or re-sorts the full command table.

use std::cell::RefCell;
use std::collections::HashSet;
use std::hash::{DefaultHasher, Hash, Hasher};
use std::rc::Rc;

use opencode_ui::keymap::{Section, all, overrides};
use rune::{Chord, KeyBindings, KeySequence, Keybind};

use crate::host::{CommandItem, SettingsHost};

pub(super) struct Entry {
    pub(super) id: String,
    pub(super) title: String,
    pub(super) section: Section,
    /// Ordered alternative bindings (`KeyBindings`); the first sequence is what the row displays.
    pub(super) bindings: KeyBindings,
}

impl Entry {
    pub(super) fn first(&self) -> &[Chord] {
        self.bindings.first().map_or(&[], KeySequence::chords)
    }
}

#[derive(Clone)]
pub(super) struct CachedEntries {
    pub(super) overrides_ver: u64,
    pub(super) catalog_digest: u64,
    pub(super) locale: &'static str,
    /// All shortcut entries sorted by `(section_index, compare_names(title), id)`.
    pub(super) entries: Rc<[Entry]>,
    /// Contiguous `(start, end)` slice in `entries` for each `Section::ALL` index.
    pub(super) sections: [(usize, usize); 6],
}

thread_local! {
    static ENTRIES_CACHE: RefCell<Option<CachedEntries>> = const { RefCell::new(None) };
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

fn keybind_bindings(kb: &Keybind) -> KeyBindings {
    KeyBindings::from_sequences(
        kb.chords().iter().copied().map(KeySequence::single).collect::<Vec<_>>(),
    )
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
        (c.id, c.title.as_str(), c.section.map(section_index), c.chord, c.has_keys, c.follows).hash(&mut h);
    }
    h.finish()
}

pub(super) fn cached_entries(s: &dyn SettingsHost) -> CachedEntries {
    let overrides_ver = overrides::version();
    let locale = opencode_i18n::locale().id();
    let catalog = s.commands_catalog();
    let catalog_digest = hash_catalog(&catalog);
    if let Some(hit) = ENTRIES_CACHE.with_borrow(|slot| {
        slot.as_ref()
            .filter(|c| c.overrides_ver == overrides_ver && c.catalog_digest == catalog_digest && c.locale == locale)
            .cloned()
    }) {
        return hit;
    }
    let mut seen: HashSet<&'static str> = HashSet::new();
    let mut out: Vec<Entry> = all()
        .iter()
        .filter(|b| b.listed)
        .map(|b| {
            seen.insert(b.id);
            let bindings = overrides::bindings(b.id)
                .unwrap_or_else(|| keybind_bindings(b.bind.default_keybind()));
            Entry { id: b.id.to_owned(), title: b.title(), section: b.section, bindings }
        })
        .collect();
    for c in catalog {
        if c.has_keys || seen.contains(c.id) {
            continue;
        }
        let stored = overrides::bindings(c.id);
        // What official lists, not what its code means to (`keybinds.tsx:171-185` with
        // `command.tsx:367-376`): the list is read from the persisted command catalog, which keeps
        // `follows` but not `hidden`, so a hidden command is listed (the updater's Check for
        // Updates) and one that follows another's keybind isn't (the browser's Close browser tab),
        // unless the user has bound it itself. Upstream's `if (opt.hidden) continue` over the
        // catalog never fires: if upstream starts persisting `hidden`, skip hidden ones here too.
        if c.follows.is_some() && stored.is_none() {
            continue;
        }
        seen.insert(c.id);
        let bindings = stored.or_else(|| c.chord.map(KeyBindings::from)).unwrap_or_default();
        let section = c.section.unwrap_or_else(|| group_for(c.id));
        out.push(Entry { id: c.id.to_owned(), title: c.title, section, bindings });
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
    let built = CachedEntries {
        overrides_ver,
        catalog_digest,
        locale,
        entries: Rc::from(out),
        sections,
    };
    ENTRIES_CACHE.with_borrow_mut(|slot| *slot = Some(built.clone()));
    built
}

pub(super) fn entries(s: &dyn SettingsHost) -> Rc<[Entry]> {
    cached_entries(s).entries
}
