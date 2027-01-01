//! Settings › Shortcuts (`settings/keybinds/keybinds.tsx`, `keybinds/machine.ts`): every command
//! by group, with recording, multi-stroke extension up to four keys, scope-aware conflict
//! detection (inline Replace for listed clashes; toast for unlisted built-ins and fixed macOS menu
//! items), per-row reset, unbind, and Reset to defaults.

mod cache;
mod conflicts;
mod leader;
mod machine;
mod render;
mod row;
#[cfg(target_arch = "wasm32")]
pub mod split_bridge;

use opencode_i18n::t;
use opencode_ui::keymap::{Bind, overrides, types_plain_text_in_field, valid_prompt_first_stroke};
use opencode_ui::palette::Pal;
use rune::El;
use rune::{Chord, ChordKey, ChordMod, Key, KeyEvent, KeyPlatform, KeySequence, TextEdit, Tx};

pub use self::conflicts::{ConflictCheck, ConflictTarget};
pub use self::machine::{Capture, Effect, Event, State};
#[cfg(not(target_arch = "wasm32"))]
pub use self::render::view;
pub(crate) use self::cache::cached_entries as cached_shortcut_entries;

/// Settings › Shortcuts page (delegates through `split_bridge` on `wasm32`).
#[cfg(target_arch = "wasm32")]
pub fn view<H: SettingsHost + 'static>(s: &H, p: &Pal) -> El {
    split_bridge::view(s, p)
}

use std::borrow::Cow;
use std::rc::Rc;

use rune::KeyBindings;

use self::cache::Entry;
#[cfg(not(target_arch = "wasm32"))]
use self::cache::{default_bindings_for, entries};
use self::conflicts::is_default_spec;
#[cfg(not(target_arch = "wasm32"))]
use self::machine::{capture_button_key, has_leader_modifier};
use crate::Settings;
#[cfg(not(target_arch = "wasm32"))]
use crate::change_settings;
use crate::host::SettingsHost;

/// Reserved capture id for the single-chord terminal leader key (`Settings::terminal_leader_key`).
pub const LEADER_KEY_ID: &str = "terminal.leaderKey";

/// Element key for the shortcuts search bar's Record-keys toggle button (`opencode#63521`).
const RECORD_KEYS_BUTTON_KEY: &str = "settings-shortcuts-record-keys";

// Associated functions only (no `self` receiver): the `wasm32` blanket impl covers every
// `H: 'static`, so call sites use explicit UFCS `<H as ShortcutsHost>::...` to avoid E0521.
pub(super) trait ShortcutsHost: 'static + Sized {
    fn with_host_mut(host: &mut Self, f: impl FnOnce(&mut dyn SettingsHost));
    fn filter_field_with(
        p: &Pal,
        key: &str,
        placeholder: &str,
        edit: &TextEdit,
        field: fn(&mut super::State) -> &mut TextEdit,
        trailing: Option<El>,
    ) -> El;
}

#[cfg(not(target_arch = "wasm32"))]
impl<H: SettingsHost + 'static> ShortcutsHost for H {
    #[inline]
    fn with_host_mut(host: &mut Self, f: impl FnOnce(&mut dyn SettingsHost)) { f(host); }
    #[inline]
    fn filter_field_with(
        p: &Pal, key: &str, placeholder: &str, edit: &TextEdit, field: fn(&mut super::State) -> &mut TextEdit, trailing: Option<El>,
    ) -> El {
        super::filter_field_with::<H>(p, key, placeholder, edit, field, trailing)
    }
}

#[cfg(target_arch = "wasm32")]
impl<H: 'static> ShortcutsHost for H {
    #[inline]
    fn with_host_mut(host: &mut Self, f: impl FnOnce(&mut dyn SettingsHost)) { split_bridge::with_settings_host_mut(host, f); }
    #[inline]
    fn filter_field_with(
        p: &Pal, key: &str, placeholder: &str, edit: &TextEdit, field: fn(&mut super::State) -> &mut TextEdit, trailing: Option<El>,
    ) -> El {
        split_bridge::filter_field_with(p, key, placeholder, edit, field, trailing)
    }
}

#[cfg(not(target_arch = "wasm32"))]
fn apply_change_settings(s: &mut dyn SettingsHost, f: impl FnOnce(&mut Settings)) { change_settings(s, f); }
#[cfg(target_arch = "wasm32")]
fn apply_change_settings(s: &mut dyn SettingsHost, f: impl FnOnce(&mut Settings)) { split_bridge::change_settings(s, f); }

#[cfg(not(target_arch = "wasm32"))]
fn step_capture(capture: &mut Capture, event: Event) -> Vec<Effect> { capture.step(event) }
#[cfg(target_arch = "wasm32")]
fn step_capture(capture: &mut Capture, event: Event) -> Vec<Effect> { split_bridge::capture_step(capture, event) }

#[cfg(not(target_arch = "wasm32"))]
fn capture_key(id: &str) -> Cow<'static, str> { capture_button_key(id) }
#[cfg(target_arch = "wasm32")]
fn capture_key(id: &str) -> Cow<'static, str> { split_bridge::capture_button_key(id) }

#[cfg(not(target_arch = "wasm32"))]
fn leader_has_modifier(chord: Chord) -> bool { has_leader_modifier(chord) }
#[cfg(target_arch = "wasm32")]
fn leader_has_modifier(chord: Chord) -> bool { split_bridge::has_leader_modifier(chord) }

#[cfg(not(target_arch = "wasm32"))]
fn default_bindings(s: &dyn SettingsHost, id: &str) -> Option<KeyBindings> { default_bindings_for(s, id) }
#[cfg(target_arch = "wasm32")]
fn default_bindings(s: &dyn SettingsHost, id: &str) -> Option<KeyBindings> { split_bridge::default_bindings_for(s, id) }

#[cfg(not(target_arch = "wasm32"))]
fn shortcut_entries(s: &dyn SettingsHost) -> Option<Rc<[Entry]>> { Some(entries(s)) }
#[cfg(target_arch = "wasm32")]
fn shortcut_entries(s: &dyn SettingsHost) -> Option<Rc<[Entry]>> { split_bridge::cached_entries(s).map(|c| c.entries) }

#[cfg(not(target_arch = "wasm32"))]
fn cancel_focus(s: &mut dyn SettingsHost, tx: &mut Tx) { cancel_on_input_focus(s, tx); }
#[cfg(target_arch = "wasm32")]
fn cancel_focus(s: &mut dyn SettingsHost, tx: &mut Tx) { split_bridge::cancel_on_input_focus(s, tx); }

fn dispatch(s: &mut dyn SettingsHost, event: Event, tx: &mut Tx) {
    let effects = step_capture(&mut s.settings_pages_mut().shortcuts.capture, event);
    for effect in effects {
        match effect {
            Effect::Bind { id, spec } => bind_impl(s, &id, &spec),
            Effect::Replace { id, spec, conflicts } => {
                let mut updates: Vec<(&str, &str)> = Vec::with_capacity(conflicts.len() + 1);
                for target in &conflicts {
                    updates.push((target.id.as_str(), target.replacement_spec.as_str()));
                }
                updates.push((id.as_str(), spec.as_str()));
                apply_keybind_updates(s, &updates);
            }
            Effect::ResetOne(id) => reset_one_impl(s, &id),
            Effect::Reset => reset_impl(s),
            Effect::ConflictToast { keys, titles } => s.toast_say(
                t!("settings.shortcuts.conflict.title").into(),
                t!(
                    "settings.shortcuts.conflict.description",
                    keybind = keys,
                    titles = titles.join(", ")
                ),
            ),
            Effect::SetFilter(text) => {
                let filter = &mut s.settings_pages_mut().shortcuts.filter;
                *filter = TextEdit::new(&text);
                filter.focused = false;
            }
            Effect::Focus { key, ring } => {
                if tx.focused() != Some(key.as_str()) {
                    tx.focus(key, ring);
                }
            }
        }
    }
}

fn start_capture(s: &mut dyn SettingsHost, event: Event, tx: &mut Tx) {
    tx.instant();
    dispatch(s, event, tx);
    let pages = s.settings_pages_mut();
    pages.shortcuts.filter.focused = false;
    pages.find.query.focused = false;
    if let Some(id) = pages.shortcuts.capture.recording().map(str::to_owned) {
        let key = capture_key(&id);
        if tx.focused() != Some(key.as_ref()) {
            tx.focus(key.into_owned(), false);
        }
    }
}

fn toggle_search_record(s: &mut dyn SettingsHost, tx: &mut Tx) {
    start_capture(s, Event::SearchToggled, tx);
    if s.settings_pages().shortcuts.capture.search_strokes().is_some()
        && tx.focused() != Some(RECORD_KEYS_BUTTON_KEY)
    {
        tx.focus(RECORD_KEYS_BUTTON_KEY, false);
    }
}

fn clear_search_record(s: &mut dyn SettingsHost, tx: &mut Tx) {
    tx.instant();
    dispatch(s, Event::SearchCleared, tx);
}

fn exit_search_record_to_text(s: &mut dyn SettingsHost, tx: &mut Tx) {
    tx.instant();
    dispatch(s, Event::Cancelled, tx);
    let pages = s.settings_pages_mut();
    pages.find.query.focused = false;
    pages.shortcuts.filter.focused = true;
}

fn unbind_shortcut(s: &mut dyn SettingsHost, id: &str, tx: &mut Tx) {
    tx.instant();
    dispatch(s, Event::Unbind(id.to_owned()), tx);
}

fn reset_one_shortcut(s: &mut dyn SettingsHost, id: &str, tx: &mut Tx) {
    tx.instant();
    dispatch(s, Event::ResetOne(id.to_owned()), tx);
}

fn confirm_replace(s: &mut dyn SettingsHost, tx: &mut Tx) {
    tx.instant();
    dispatch(s, Event::ConfirmReplace, tx);
}

fn cancel_conflict(s: &mut dyn SettingsHost, tx: &mut Tx) {
    tx.instant();
    dispatch(s, Event::Escape, tx);
}

fn reset_button_pressed(s: &mut dyn SettingsHost, tx: &mut Tx) {
    dispatch(s, Event::Reset, tx);
}

fn apply_keybind_updates(s: &mut dyn SettingsHost, updates: &[(&str, &str)]) {
    let resolved: Vec<(String, Option<&'static str>, Option<String>)> = updates
        .iter()
        .map(|(id, spec)| {
            let trimmed = spec.trim();
            let is_default =
                default_bindings(s, id).is_some_and(|def| is_default_spec(trimmed, &def));
            ((*id).to_owned(), overrides::legacy_id_for(id), (!is_default).then(|| trimmed.to_owned()))
        })
        .collect();
    apply_change_settings(s, |x| {
        for (id, legacy, value) in resolved {
            if let Some(old) = legacy {
                x.keybinds.remove(old);
            }
            match value {
                Some(spec) => {
                    x.keybinds.insert(id, spec);
                }
                None => {
                    x.keybinds.remove(&id);
                }
            }
        }
    });
    overrides::apply(&s.settings().keybinds);
}

/// Saves `spec` as command `id`'s keys, removing any legacy id or redundant default entry.
///
/// Internal Shortcuts-UI callback with no external callers; on `wasm32` it delegates through
/// `split_bridge` and no-ops if called before the `settings_shortcuts` chunk loads (unsplit
/// builds install hooks eagerly before Frame 0).
pub fn bind(s: &mut dyn SettingsHost, id: &str, spec: &str) {
    #[cfg(target_arch = "wasm32")]
    {
        split_bridge::bind(s, id, spec);
    }
    #[cfg(not(target_arch = "wasm32"))]
    {
        bind_impl(s, id, spec);
    }
}

fn bind_impl(s: &mut dyn SettingsHost, id: &str, spec: &str) {
    if id == LEADER_KEY_ID {
        let next = (!spec.is_empty() && !spec.eq_ignore_ascii_case("none")).then(|| spec.to_owned());
        apply_change_settings(s, |x| x.terminal_leader_key = next);
        return;
    }
    apply_keybind_updates(s, &[(id, spec)]);
}

/// Restores command `id` (and any legacy id it was saved under) to its default shortcut.
///
/// Internal Shortcuts-UI callback with no external callers; on `wasm32` it delegates through
/// `split_bridge` and no-ops if called before the `settings_shortcuts` chunk loads.
pub fn reset_one(s: &mut dyn SettingsHost, id: &str) {
    #[cfg(target_arch = "wasm32")]
    {
        split_bridge::reset_one(s, id);
    }
    #[cfg(not(target_arch = "wasm32"))]
    {
        reset_one_impl(s, id);
    }
}

fn reset_one_impl(s: &mut dyn SettingsHost, id: &str) {
    if id == LEADER_KEY_ID {
        apply_change_settings(s, |x| x.terminal_leader_key = None);
        return;
    }
    let id = id.to_owned();
    let legacy = overrides::legacy_id_for(&id);
    apply_change_settings(s, |x| {
        x.keybinds.remove(&id);
        if let Some(old) = legacy {
            x.keybinds.remove(old);
        }
    });
    overrides::apply(&s.settings().keybinds);
}

/// Restores all shortcuts and the terminal leader key to their defaults.
///
/// Internal Shortcuts-UI callback with no external callers; on `wasm32` it delegates through
/// `split_bridge` and no-ops if called before the `settings_shortcuts` chunk loads.
pub fn reset(s: &mut dyn SettingsHost) {
    #[cfg(target_arch = "wasm32")]
    {
        split_bridge::reset(s);
    }
    #[cfg(not(target_arch = "wasm32"))]
    {
        reset_impl(s);
    }
}

fn reset_impl(s: &mut dyn SettingsHost) {
    s.settings_pages_mut().shortcuts.capture = Capture::Idle;
    apply_change_settings(s, |x| {
        x.keybinds.clear();
        x.terminal_leader_key = None;
    });
    overrides::apply(&s.settings().keybinds);
    s.toast_say(
        t!("settings.shortcuts.reset.toast.title").into(),
        t!("settings.shortcuts.reset.toast.description").into(),
    );
}

fn chord_of(ev: &KeyEvent, tx: &Tx) -> Option<Chord> {
    let mac = KeyPlatform::current() == KeyPlatform::Mac;
    let key = match &ev.key {
        Key::Command(c) => ChordKey::Char(*c),
        Key::Text(t) => {
            let mut chars = t.chars();
            let c = chars.next().filter(|_| chars.next().is_none())?;
            let c = if c == ' ' || (c.is_control() && tx.key_base() == Some(' ')) {
                ' '
            } else {
                tx.key_base()
                    .filter(|b| b.is_ascii() && !b.is_whitespace())
                    .or_else(|| rune::fold_ctrl_char(ev))
                    .unwrap_or(c)
            };
            ChordKey::Char(c.to_ascii_lowercase())
        }
        Key::Enter => ChordKey::Enter,
        Key::Tab => ChordKey::Tab,
        Key::Backspace => ChordKey::Backspace,
        Key::Delete => ChordKey::Delete,
        Key::Insert => ChordKey::Insert,
        Key::Home => ChordKey::Home,
        Key::End => ChordKey::End,
        Key::PageUp => ChordKey::PageUp,
        Key::PageDown => ChordKey::PageDown,
        Key::Left => ChordKey::Left,
        Key::Right => ChordKey::Right,
        Key::Up => ChordKey::Up,
        Key::Down => ChordKey::Down,
        Key::Function(n) => ChordKey::Function(*n),
        _ => return None,
    };
    let m = ev.mods;
    let mut chord = Chord::new(key);
    if if mac { m.cmd || m.logo } else { m.cmd || m.ctrl } {
        chord = chord.with(ChordMod::Primary);
    }
    if mac && m.ctrl {
        chord = chord.with(ChordMod::Ctrl);
    }
    if !mac && m.logo {
        chord = chord.with(ChordMod::Super);
    }
    if m.alt {
        chord = chord.with(ChordMod::Alt);
    }
    if m.shift {
        chord = chord.with(ChordMod::Shift);
    }
    if tx.key_modifier_state().hyper() {
        chord = chord.with(ChordMod::Hyper);
    }
    Some(chord)
}

/// Cancels any active capture or inline conflict prompt when focus moves into a text input.
pub(crate) fn cancel_on_input_focus(s: &mut dyn SettingsHost, tx: &mut Tx) {
    let capture = &s.settings_pages().shortcuts.capture;
    if capture.is_capturing() || capture.is_conflicting() {
        tx.instant();
        #[cfg(target_arch = "wasm32")]
        {
            s.settings_pages_mut().shortcuts.capture = Capture::Idle;
        }
        #[cfg(not(target_arch = "wasm32"))]
        {
            dispatch(s, Event::Cancelled, tx);
        }
    }
}

/// Captures keys while recording or searching by keys before Rune's focus traversal (`Tab`,
/// `Shift+Tab`, `Option+Tab`, `F6`) and button `Space` activation consume them, and lets `Escape`
/// cancel an inline conflict bar without closing Settings.
/// Renders the terminal leader key row for Settings › Terminal.
pub(crate) fn terminal_leader_row<H: SettingsHost + 'static>(s: &H, p: &Pal) -> Option<El> {
    #[cfg(target_arch = "wasm32")]
    { split_bridge::leader_row(s, p) }
    #[cfg(not(target_arch = "wasm32"))]
    { Some(leader::leader_row::<H>(s, p)) }
}

pub(crate) fn preview_key(s: &mut dyn SettingsHost, ev: &KeyEvent, tx: &mut Tx) -> bool {
    if !matches!(s.settings_pages().page, super::Page::Shortcuts | super::Page::Terminal) {
        return false;
    }
    let capture = &s.settings_pages().shortcuts.capture;
    if capture.is_capturing() || (capture.is_conflicting() && ev.key == Key::Escape) {
        return key(s, ev, tx);
    }
    false
}

/// Handles keys for active shortcut capture, key-search capture, and inline conflict dismissal.
pub fn key(s: &mut dyn SettingsHost, ev: &KeyEvent, tx: &mut Tx) -> bool {
    if !matches!(s.settings_pages().page, super::Page::Shortcuts | super::Page::Terminal) {
        return false;
    }
    #[cfg(target_arch = "wasm32")]
    {
        split_bridge::key(s, ev, tx)
    }
    #[cfg(not(target_arch = "wasm32"))]
    {
        key_impl(s, ev, tx)
    }
}

fn key_impl(s: &mut dyn SettingsHost, ev: &KeyEvent, tx: &mut Tx) -> bool {
    let editing = s.settings_pages().shortcuts.filter.focused
        || s.settings_pages().find.query.focused
        || tx.text_focused();
    if editing {
        let was_capturing = s.settings_pages().shortcuts.capture.is_capturing();
        cancel_focus(s, tx);
        return was_capturing;
    }
    if s.settings_pages().shortcuts.capture.is_conflicting() {
        if ev.key == Key::Escape {
            if !tx.key_repeat() {
                tx.instant();
                dispatch(s, Event::Escape, tx);
            }
            return true;
        }
        return false;
    }
    if !s.settings_pages().shortcuts.capture.is_capturing() {
        return false;
    }
    if tx.key_repeat() {
        return true;
    }
    tx.instant();
    let bare = !(ev.mods.cmd
        || ev.mods.ctrl
        || ev.mods.alt
        || ev.mods.shift
        || ev.mods.logo
        || tx.key_modifier_state().hyper());
    let event = match &ev.key {
        Key::Escape => Event::Escape,
        Key::Backspace | Key::Delete if bare => Event::Backspace,
        Key::Modifier { .. } => return true,
        _ => {
            let Some(chord) = chord_of(ev, tx) else { return true };
            let Some(id) = s.settings_pages().shortcuts.capture.recording().map(str::to_owned) else {
                dispatch(s, Event::Stroke { chord, conflicts: ConflictCheck::None }, tx);
                return true;
            };
            if id == LEADER_KEY_ID {
                if !leader_has_modifier(chord) {
                    return true;
                }
                dispatch(s, Event::Stroke { chord, conflicts: ConflictCheck::None }, tx);
                return true;
            }
            let prefix = s.settings_pages().shortcuts.capture.prefix();
            if prefix.is_empty()
                && Bind::by_id(&id).is_some_and(Bind::is_prompt)
                && !valid_prompt_first_stroke(chord)
            {
                s.toast_say(t!("rune.settings.shortcuts.promptNeedsModifier").into(), String::new());
                return true;
            }
            let mut strokes = prefix.to_vec();
            strokes.push(chord);
            let Ok(candidate) = KeySequence::from_chords(strokes) else { return true };
            let Some(list) = shortcut_entries(s) else { return true };
            let result = conflicts::check(&list, &id, &candidate);
            Event::Stroke { chord, conflicts: result }
        }
    };
    dispatch(s, event, tx);
    true
}

/// Runs a palette command the user bound in Settings (one with no row in the keymap table).
pub fn run_bound(s: &mut dyn SettingsHost, ev: &KeyEvent, tx: &mut Tx) -> bool {
    if types_plain_text_in_field(ev, tx) {
        return false;
    }
    let Some((id, _)) = overrides::commands().into_iter().find(|(_, k)| k.matches_tx(ev, tx)) else {
        return false;
    };
    if !s.has_command(&id) {
        return false;
    }
    tx.instant();
    s.run_command(&id, tx);
    true
}
