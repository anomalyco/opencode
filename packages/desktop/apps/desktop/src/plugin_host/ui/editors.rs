//! The text fields plugins draw (`ctx:CreateEditor`, `ui.field`): owned by the window's host, so
//! typing, IME, selection and undo stay native and a hot reload keeps them. A plugin's n-th
//! editor is the same field from one setup to the next.

use std::cell::{Cell, RefCell};
use std::hash::{Hash, Hasher};

use rune::TextEdit;
use rustc_hash::{FxHashMap, FxHashSet};

use crate::App;
use crate::plugin_host::{bump, cx};

struct EditorEntry {
    edit: TextEdit,
    /// Cached `version_of(Some(&edit))`, invalidated on every mutation.
    cached_version: Cell<Option<u64>>,
    /// Cached `hash_str(&edit.text)`, invalidated on every mutation.
    cached_text_hash: Cell<Option<u64>>,
}

impl EditorEntry {
    fn new(edit: TextEdit) -> Self {
        Self { edit, cached_version: Cell::new(None), cached_text_hash: Cell::new(None) }
    }

    #[inline]
    fn invalidate(&self) {
        self.cached_version.set(None);
        self.cached_text_hash.set(None);
    }

    #[inline]
    fn edit_mut(&mut self) -> &mut TextEdit {
        self.invalidate();
        &mut self.edit
    }

    #[inline]
    fn version(&self) -> u64 {
        if let Some(v) = self.cached_version.get() {
            return v;
        }
        let v = version_of(Some(&self.edit));
        self.cached_version.set(Some(v));
        v
    }

    #[inline]
    fn text_hash(&self) -> u64 {
        if let Some(h) = self.cached_text_hash.get() {
            return h;
        }
        let h = hash_str(self.edit.text.as_str());
        self.cached_text_hash.set(Some(h));
        h
    }
}

/// Every plugin's fields in one window, indexed in O(1) by `plugin` and `index` with cached
/// version and text hashes invalidated on every mutation.
#[derive(Default)]
pub struct EditorStore {
    by_plugin: FxHashMap<String, FxHashMap<usize, EditorEntry>>,
}

impl EditorStore {
    #[inline]
    fn get_entry(&self, plugin: &str, index: usize) -> Option<&EditorEntry> {
        self.by_plugin.get(plugin)?.get(&index)
    }

    #[inline]
    pub fn get(&self, plugin: &str, index: usize) -> Option<&TextEdit> {
        self.get_entry(plugin, index).map(|e| &e.edit)
    }

    #[inline]
    pub fn is_empty(&self) -> bool {
        self.by_plugin.is_empty()
    }

    #[inline]
    pub fn version(&self, plugin: &str, index: usize) -> u64 {
        match self.get_entry(plugin, index) {
            Some(entry) => entry.version(),
            None => version_of(None),
        }
    }

    #[inline]
    pub fn text_hash(&self, plugin: &str, index: usize) -> u64 {
        match self.get_entry(plugin, index) {
            Some(entry) => entry.text_hash(),
            None => hash_str(""),
        }
    }

    pub fn iter(&self) -> impl Iterator<Item = (&str, usize, &TextEdit)> {
        self.by_plugin.iter().flat_map(|(plugin, map)| {
            map.iter().map(move |(&index, entry)| (plugin.as_str(), index, &entry.edit))
        })
    }

    pub fn any_focused(&self) -> bool {
        self.by_plugin.values().any(|map| map.values().any(|e| e.edit.focused))
    }

    pub fn plugin_focused(&self, plugin: &str) -> bool {
        self.by_plugin.get(plugin).is_some_and(|map| map.values().any(|e| e.edit.focused))
    }

    fn ensure(&mut self, plugin: &str, index: usize, initial: &str) -> bool {
        if let Some(map) = self.by_plugin.get_mut(plugin) {
            match map.entry(index) {
                std::collections::hash_map::Entry::Occupied(_) => false,
                std::collections::hash_map::Entry::Vacant(slot) => {
                    slot.insert(EditorEntry::new(TextEdit::new(initial)));
                    true
                }
            }
        } else {
            let mut map = FxHashMap::default();
            map.insert(index, EditorEntry::new(TextEdit::new(initial)));
            self.by_plugin.insert(plugin.to_owned(), map);
            true
        }
    }

    fn get_mut_existing(&mut self, plugin: &str, index: usize) -> Option<&mut TextEdit> {
        self.by_plugin.get_mut(plugin)?.get_mut(&index).map(EditorEntry::edit_mut)
    }

    fn get_or_insert_mut(&mut self, plugin: &str, index: usize) -> &mut TextEdit {
        self.by_plugin
            .entry(plugin.to_owned())
            .or_default()
            .entry(index)
            .or_insert_with(|| EditorEntry::new(TextEdit::new("")))
            .edit_mut()
    }

    pub fn blur_all(&mut self) {
        for map in self.by_plugin.values_mut() {
            for entry in map.values_mut() {
                if entry.edit.focused {
                    entry.edit.focused = false;
                    entry.invalidate();
                }
            }
        }
    }

    #[cfg(feature = "perf-monitor")]
    pub(crate) fn estimated_bytes(&self) -> usize {
        let mut total = self
            .by_plugin
            .capacity()
            .saturating_mul(size_of::<String>() + size_of::<FxHashMap<usize, EditorEntry>>() + 1);
        for (plugin, map) in &self.by_plugin {
            total = total.saturating_add(plugin.capacity()).saturating_add(
                map.capacity()
                    .saturating_mul(size_of::<usize>() + size_of::<EditorEntry>() + 1),
            );
            for entry in map.values() {
                total = total.saturating_add(entry.edit.text.capacity());
            }
        }
        total
    }
}

/// Every plugin's fields in one window, by `(plugin, index)`.
pub type Editors = RefCell<EditorStore>;

thread_local! {
    /// One-shot paste markers set on Mod+V before the next `Changed` read so paste never triggers
    /// inline address-bar completion (matching official `panel.tsx:1074` `insertText` gate).
    static PASTED: RefCell<FxHashSet<(String, usize)>> = RefCell::new(FxHashSet::default());
}

pub fn mark_pasted(plugin: &str, index: usize) {
    PASTED.with(|p| {
        p.borrow_mut().insert((plugin.to_owned(), index));
    });
}

#[cfg(not(target_arch = "wasm32"))]
pub fn take_pasted(plugin: &str, index: usize) -> bool {
    PASTED.with(|p| p.borrow_mut().remove(&(plugin.to_owned(), index)))
}

pub fn is_composing(app: &App, plugin: &str, index: usize) -> bool {
    rune::Tracked::untracked(&app.plugins).editors.borrow().get(plugin, index).is_some_and(|t| t.preedit().is_some())
}

fn with<R>(f: impl FnOnce(&Editors) -> R) -> Option<R> {
    cx::with_app(|app| f(&rune::Tracked::untracked(&app.plugins).editors))
}

/// Makes field `index` of `plugin` if this window has none yet.
pub fn ensure(plugin: &str, index: usize, initial: &str) {
    let inserted = with(|e| e.borrow_mut().ensure(plugin, index, initial)).unwrap_or(false);
    if inserted {
        crate::plugin_host::bump_signal_epoch();
    }
}

pub fn text(plugin: &str, index: usize) -> String {
    with(|e| e.borrow().get(plugin, index).map(|t| t.text.clone())).flatten().unwrap_or_default()
}

/// Changes with the field's text, selection, composition and focus.
pub fn version(plugin: &str, index: usize) -> f64 {
    with(|e| e.borrow().version(plugin, index)).unwrap_or(0) as f64
}

pub fn version_in(app: &App, plugin: &str, index: usize) -> u64 {
    rune::Tracked::untracked(&app.plugins).editors.borrow().version(plugin, index)
}

fn version_of(edit: Option<&TextEdit>) -> u64 {
    let mut h = std::hash::DefaultHasher::new();
    edit.hash(&mut h);
    h.finish() >> 11
}

fn hash_str(text: &str) -> u64 {
    let mut h = std::hash::DefaultHasher::new();
    text.hash(&mut h);
    h.finish()
}

pub fn set_text(plugin: &str, index: usize, text: &str) {
    with(|e| {
        if let Some(edit) = e.borrow_mut().get_mut_existing(plugin, index) {
            edit.replace_text(text);
        }
    });
    bump();
}

/// Restore the prompt `entry`, including selected references, to field
/// `index` of `plugin` when a different draft takes over that editor.
pub(crate) fn set_entry(plugin: &str, index: usize, entry: &session_view::composer::history::Entry) {
    with(|e| {
        if let Some(edit) = e.borrow_mut().get_mut_existing(plugin, index) {
            entry.put(edit, entry.text.len());
        }
    });
    bump();
}

pub fn focus(plugin: &str, index: usize) {
    let changed = with(|e| {
        e.borrow_mut().get_mut_existing(plugin, index).is_some_and(|edit| {
            let was = edit.focused;
            edit.focused = true;
            !was
        })
    })
    .unwrap_or(false);
    if changed {
        crate::plugin_host::bump_signal_epoch();
    }
}

pub fn blur(plugin: &str, index: usize) {
    let changed = with(|e| {
        e.borrow_mut().get_mut_existing(plugin, index).is_some_and(|edit| {
            let was = edit.focused;
            edit.focused = false;
            was
        })
    })
    .unwrap_or(false);
    if changed {
        crate::plugin_host::bump_signal_epoch();
    }
}

pub fn select_all(plugin: &str, index: usize) {
    with(|e| {
        if let Some(edit) = e.borrow_mut().get_mut_existing(plugin, index) {
            let len = edit.text.len();
            edit.set_selection(0, len);
        }
    });
}

pub fn selection(plugin: &str, index: usize) -> (usize, usize) {
    with(|e| e.borrow().get(plugin, index).map(TextEdit::range))
        .flatten()
        .unwrap_or((0, 0))
}

pub fn set_selection(plugin: &str, index: usize, anchor: usize, focus: usize) -> bool {
    let changed = with(|e| {
        let mut editors = e.borrow_mut();
        let Some(edit) = editors.get_mut_existing(plugin, index) else { return false };
        let before = (edit.anchor, edit.focus);
        edit.set_selection(anchor, focus);
        before != (edit.anchor, edit.focus)
    })
    .unwrap_or(false);
    if changed {
        bump();
    }
    changed
}

pub(crate) fn utf8_to_utf16(text: &str, byte_idx: usize) -> usize {
    let clamped = text.floor_char_boundary(byte_idx.min(text.len()));
    text[..clamped].encode_utf16().count()
}

pub(crate) fn utf16_to_utf8(text: &str, u16_idx: usize) -> usize {
    let mut seen = 0usize;
    for (byte_idx, ch) in text.char_indices() {
        let next = seen + ch.len_utf16();
        if u16_idx <= seen || u16_idx < next {
            return byte_idx;
        }
        seen = next;
    }
    text.len()
}

pub fn selection_utf16(plugin: &str, index: usize) -> (usize, usize) {
    with(|e| {
        e.borrow().get(plugin, index).map(|edit| {
            let (start, stop) = edit.range();
            (utf8_to_utf16(&edit.text, start), utf8_to_utf16(&edit.text, stop))
        })
    })
    .flatten()
    .unwrap_or((0, 0))
}

pub fn set_selection_utf16(plugin: &str, index: usize, anchor: usize, focus: usize) -> bool {
    let changed = with(|e| {
        let mut editors = e.borrow_mut();
        let Some(edit) = editors.get_mut_existing(plugin, index) else { return false };
        let a = utf16_to_utf8(&edit.text, anchor);
        let b = utf16_to_utf8(&edit.text, focus);
        let before = (edit.anchor, edit.focus);
        edit.set_selection(a, b);
        before != (edit.anchor, edit.focus)
    })
    .unwrap_or(false);
    if changed {
        bump();
    }
    changed
}

pub fn insert(plugin: &str, index: usize, text: &str) -> bool {
    let changed = with(|e| {
        let mut editors = e.borrow_mut();
        let Some(edit) = editors.get_mut_existing(plugin, index) else { return false };
        let before_text = edit.text.clone();
        let before_sel = (edit.anchor, edit.focus);
        edit.insert(text);
        before_text != edit.text || before_sel != (edit.anchor, edit.focus)
    })
    .unwrap_or(false);
    if changed {
        bump();
    }
    changed
}

pub fn undo(plugin: &str, index: usize) -> bool {
    let changed = with(|e| {
        let mut editors = e.borrow_mut();
        let Some(edit) = editors.get_mut_existing(plugin, index) else { return false };
        let before_text = edit.text.clone();
        let before_sel = (edit.anchor, edit.focus);
        edit.undo();
        before_text != edit.text || before_sel != (edit.anchor, edit.focus)
    })
    .unwrap_or(false);
    if changed {
        bump();
    }
    changed
}

pub fn redo(plugin: &str, index: usize) -> bool {
    let changed = with(|e| {
        let mut editors = e.borrow_mut();
        let Some(edit) = editors.get_mut_existing(plugin, index) else { return false };
        let before_text = edit.text.clone();
        let before_sel = (edit.anchor, edit.focus);
        edit.redo();
        before_text != edit.text || before_sel != (edit.anchor, edit.focus)
    })
    .unwrap_or(false);
    if changed {
        bump();
    }
    changed
}

/// Returns `(start, end, len, composing, focused)` in UTF-8 bytes for `plugin`'s editor `index`.
#[cfg(not(target_arch = "wasm32"))]
pub fn selection_in(app: &App, plugin: &str, index: usize) -> (usize, usize, usize, bool, bool) {
    let editors = rune::Tracked::untracked(&app.plugins).editors.borrow();
    editors.get(plugin, index).map_or((0, 0, 0, false, false), |t| {
        (t.anchor.min(t.focus), t.anchor.max(t.focus), t.text.len(), t.preedit().is_some(), t.focused)
    })
}

pub fn focused(plugin: &str, index: usize) -> bool {
    with(|e| e.borrow().get(plugin, index).is_some_and(|t| t.focused)).unwrap_or(false)
}

/// Whether field `index` of `plugin` has the keyboard.
pub fn focused_in(app: &App, plugin: &str, index: usize) -> bool {
    rune::Tracked::untracked(&app.plugins).editors.borrow().get(plugin, index).is_some_and(|t| t.focused)
}

/// Whether any plugin field in this window has the keyboard.
pub fn any_focused(app: &App) -> bool {
    rune::Tracked::untracked(&app.plugins).editors.borrow().any_focused()
}

/// Whether one of `plugin`'s fields has the keyboard.
pub fn plugin_focused(app: &App, plugin: &str) -> bool {
    rune::Tracked::untracked(&app.plugins).editors.borrow().plugin_focused(plugin)
}

/// What an edit of field `index` of `plugin` changes.
pub fn get_mut<'a>(app: &'a mut App, plugin: &str, index: usize) -> &'a mut TextEdit {
    app.plugins.editors.get_mut().get_or_insert_mut(plugin, index)
}

/// Applies text/selection/focus synced back from an auxiliary plugin window's shadow editor.
#[cfg(not(target_arch = "wasm32"))]
pub fn sync_from_aux(
    app: &mut App,
    plugin: &str,
    index: usize,
    text: &str,
    anchor: usize,
    focus: usize,
    focused: bool,
) -> bool {
    let Some(edit) = app.plugins.editors.get_mut().get_mut_existing(plugin, index) else {
        return false;
    };
    let text_changed = edit.text != text;
    let a = text.floor_char_boundary(anchor.min(text.len()));
    let b = text.floor_char_boundary(focus.min(text.len()));
    let sel_changed = edit.anchor != a || edit.focus != b;
    let focus_changed = edit.focused != focused;
    if !text_changed && !sel_changed && !focus_changed {
        return false;
    }
    if text_changed {
        edit.text.clear();
        edit.text.push_str(text);
    }
    if text_changed || sel_changed {
        edit.set_selection(a, b);
    }
    edit.focused = focused;
    bump();
    text_changed
}

pub fn text_in(app: &App, plugin: &str, index: usize) -> String {
    rune::Tracked::untracked(&app.plugins).editors.borrow().get(plugin, index).map(|t| t.text.clone()).unwrap_or_default()
}

/// Hash of field `index` of `plugin`'s text without allocating a key or cloning the text buffer.
pub fn text_hash_in(app: &App, plugin: &str, index: usize) -> u64 {
    rune::Tracked::untracked(&app.plugins).editors.borrow().text_hash(plugin, index)
}

/// A plugin's field took an edit (a press focuses it, keys type in it): when its plugin's tab is the one a
/// side pane shows, the side region has the keyboard, as Desktop's side focus follows a focus or
/// click inside `#review-panel`.
pub fn note_side_field(app: &mut App, plugin: &str) {
    if app.kernel.slots.get(&crate::panels::SIDE).focus.is_quiet() {
        app.kernel.slots.get_mut(&crate::panels::SIDE).focus.wake();
    }
    if app.kernel.slots.get(&crate::panels::SIDE).focus.is_focused() && !app.composer.focused {
        return;
    }
    let shown = crate::panels::SESSION_PANES.into_iter().find(|&pane| {
        app.pane_shown_tab(pane).and_then(|key| app.resolve_side_region()?.entry(&key).map(|e| e.plugin == plugin)).unwrap_or(false)
    });
    if let Some(pane) = shown {
        let side = app.kernel.slots.get_mut(&crate::panels::SIDE);
        side.focus.focus();
        side.active_pane_focus = pane;
    }
}
