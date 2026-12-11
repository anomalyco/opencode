//! The text fields plugins draw (`ctx:CreateEditor`, `ui.field`): owned by the window's host, so
//! typing, IME, selection and undo stay native and a hot reload keeps them. A plugin's n-th
//! editor is the same field from one setup to the next.

use std::cell::RefCell;
use std::hash::{Hash, Hasher};

use rune::TextEdit;
use rustc_hash::{FxHashMap, FxHashSet};

use crate::App;
use crate::plugin_host::{bump, cx};

/// Every plugin's fields in one window, by `(plugin, index)`.
pub type Editors = RefCell<FxHashMap<(String, usize), TextEdit>>;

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

pub fn take_pasted(plugin: &str, index: usize) -> bool {
    PASTED.with(|p| p.borrow_mut().remove(&(plugin.to_owned(), index)))
}

pub fn is_composing(app: &App, plugin: &str, index: usize) -> bool {
    app.plugins
        .editors
        .borrow()
        .get(&(plugin.to_owned(), index))
        .is_some_and(|t| t.preedit().is_some())
}

fn with<R>(f: impl FnOnce(&Editors) -> R) -> Option<R> {
    cx::with_app(|app| f(&app.plugins.editors))
}

/// Makes field `index` of `plugin` if this window has none yet.
pub fn ensure(plugin: &str, index: usize, initial: &str) {
    let inserted = with(|e| match e.borrow_mut().entry((plugin.to_owned(), index)) {
        std::collections::hash_map::Entry::Occupied(_) => false,
        std::collections::hash_map::Entry::Vacant(slot) => {
            slot.insert(TextEdit::new(initial));
            true
        }
    })
    .unwrap_or(false);
    if inserted {
        crate::plugin_host::bump_signal_epoch();
    }
}

pub fn text(plugin: &str, index: usize) -> String {
    with(|e| e.borrow().get(&(plugin.to_owned(), index)).map(|t| t.text.clone())).flatten().unwrap_or_default()
}

/// Changes with the field's text, selection, composition and focus.
pub fn version(plugin: &str, index: usize) -> f64 {
    with(|e| version_of(e.borrow().get(&(plugin.to_owned(), index)))).unwrap_or(0) as f64
}

pub fn version_in(app: &App, plugin: &str, index: usize) -> u64 {
    version_of(app.plugins.editors.borrow().get(&(plugin.to_owned(), index)))
}

fn version_of(edit: Option<&TextEdit>) -> u64 {
    let mut h = std::hash::DefaultHasher::new();
    edit.hash(&mut h);
    h.finish() >> 11
}

pub fn set_text(plugin: &str, index: usize, text: &str) {
    with(|e| {
        if let Some(edit) = e.borrow_mut().get_mut(&(plugin.to_owned(), index)) {
            edit.replace_text(text);
        }
    });
    bump();
}

pub fn focus(plugin: &str, index: usize) {
    let changed = with(|e| {
        e.borrow_mut().get_mut(&(plugin.to_owned(), index)).is_some_and(|edit| {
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
        e.borrow_mut().get_mut(&(plugin.to_owned(), index)).is_some_and(|edit| {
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
        if let Some(edit) = e.borrow_mut().get_mut(&(plugin.to_owned(), index)) {
            let len = edit.text.len();
            edit.set_selection(0, len);
        }
    });
}

pub fn selection(plugin: &str, index: usize) -> (usize, usize) {
    with(|e| e.borrow().get(&(plugin.to_owned(), index)).map(TextEdit::range))
        .flatten()
        .unwrap_or((0, 0))
}

pub fn set_selection(plugin: &str, index: usize, anchor: usize, focus: usize) -> bool {
    let changed = with(|e| {
        let mut editors = e.borrow_mut();
        let Some(edit) = editors.get_mut(&(plugin.to_owned(), index)) else { return false };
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

pub fn insert(plugin: &str, index: usize, text: &str) -> bool {
    let changed = with(|e| {
        let mut editors = e.borrow_mut();
        let Some(edit) = editors.get_mut(&(plugin.to_owned(), index)) else { return false };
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
        let Some(edit) = editors.get_mut(&(plugin.to_owned(), index)) else { return false };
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
        let Some(edit) = editors.get_mut(&(plugin.to_owned(), index)) else { return false };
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

fn find<'a>(editors: &'a FxHashMap<(String, usize), TextEdit>, plugin: &str, index: usize) -> Option<&'a TextEdit> {
    editors.iter().find(|((p, i), _)| *i == index && p == plugin).map(|(_, t)| t)
}

/// Returns `(start, end, len, composing, focused)` in UTF-8 bytes for `plugin`'s editor `index`.
#[cfg(not(target_arch = "wasm32"))]
pub fn selection_in(app: &App, plugin: &str, index: usize) -> (usize, usize, usize, bool, bool) {
    let editors = app.plugins.editors.borrow();
    find(&editors, plugin, index).map_or((0, 0, 0, false, false), |t| {
        (t.anchor.min(t.focus), t.anchor.max(t.focus), t.text.len(), t.preedit().is_some(), t.focused)
    })
}

pub fn focused(plugin: &str, index: usize) -> bool {
    with(|e| find(&e.borrow(), plugin, index).is_some_and(|t| t.focused)).unwrap_or(false)
}

/// Whether field `index` of `plugin` has the keyboard.
pub fn focused_in(app: &App, plugin: &str, index: usize) -> bool {
    find(&app.plugins.editors.borrow(), plugin, index).is_some_and(|t| t.focused)
}

/// Whether any plugin field in this window has the keyboard.
pub fn any_focused(app: &App) -> bool {
    app.plugins.editors.borrow().values().any(|t| t.focused)
}

/// Whether one of `plugin`'s fields has the keyboard.
pub fn plugin_focused(app: &App, plugin: &str) -> bool {
    rune::Tracked::untracked(&app.plugins).editors.borrow().iter().any(|((p, _), t)| p == plugin && t.focused)
}

/// What an edit of field `index` of `plugin` changes.
pub fn get_mut<'a>(app: &'a mut App, plugin: &str, index: usize) -> &'a mut TextEdit {
    app.plugins.editors.get_mut().entry((plugin.to_owned(), index)).or_insert_with(|| TextEdit::new(""))
}

pub fn text_in(app: &App, plugin: &str, index: usize) -> String {
    find(&app.plugins.editors.borrow(), plugin, index).map(|t| t.text.clone()).unwrap_or_default()
}

/// Hash of field `index` of `plugin`'s text without allocating a key or cloning the text buffer.
pub fn text_hash_in(app: &App, plugin: &str, index: usize) -> u64 {
    let editors = app.plugins.editors.borrow();
    let text = find(&editors, plugin, index).map_or("", |t| t.text.as_str());
    let mut h = std::hash::DefaultHasher::new();
    text.hash(&mut h);
    h.finish()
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
