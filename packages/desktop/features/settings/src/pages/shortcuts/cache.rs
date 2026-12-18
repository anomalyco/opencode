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

use opencode_ui::keymap::{Section, all, overrides, sequence};
use rune::{Chord, KeyBindings, KeySequence, Keybind};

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

pub(super) struct Entry {
    pub(super) id: String,
    pub(super) title: String,
    pub(super) section: Section,
    /// Ordered alternative bindings (`KeyBindings`); the first sequence is what the row displays.
    pub(super) bindings: KeyBindings,
    /// Preformatted localized display labels matching `bindings.sequences()` in order.
    pub(super) labels: Box<[Box<str>]>,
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

#[derive(Clone)]
pub(super) struct CachedEntries {
    instance_id: u64,
    pub(super) overrides_ver: u64,
    catalog_ver: u64,
    pub(super) catalog_digest: u64,
    pub(super) locale: &'static str,
    /// All shortcut entries sorted by `(section_index, compare_names(title), id)`.
    pub(super) entries: Rc<[Entry]>,
    /// Contiguous `(start, end)` slice in `entries` for each `Section::ALL` index.
    pub(super) sections: [(usize, usize); 6],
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
    let mut seen: HashSet<&'static str> = HashSet::new();
    let mut out: Vec<Entry> = all()
        .iter()
        .filter(|b| b.listed)
        .map(|b| {
            seen.insert(b.id);
            let bindings = overrides::bindings(b.id)
                .unwrap_or_else(|| keybind_bindings(b.bind.default_keybind()));
            let labels = format_labels(&bindings);
            Entry { id: b.id.to_owned(), title: b.title(), section: b.section, bindings, labels }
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
        let labels = format_labels(&bindings);
        let section = c.section.unwrap_or_else(|| group_for(c.id));
        out.push(Entry { id: c.id.to_owned(), title: c.title, section, bindings, labels });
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
        instance_id,
        overrides_ver,
        catalog_ver,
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
