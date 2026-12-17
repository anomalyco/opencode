//! Settings › Shortcuts (`settings/keybinds/keybinds.tsx`, `keybinds/machine.ts`): every command
//! by group (General, Session, Navigation, Model and agent, Terminal, Prompt), each with its
//! shortcut or Unassigned. Pressing one records the next key: Escape stops, Backspace or Delete
//! alone unbinds, a key another command's shortcut starts with (or that starts with it) is refused
//! with a toast naming it, any other becomes the command's. The row just saved offers + to add a
//! key, up to four: a chord such as Ctrl+K Ctrl+C (opencode#64395). Unbind clears it while
//! recording; Reset to defaults clears every change.

mod cache;
mod render;

pub use render::view;

use opencode_i18n::t;
use opencode_ui::keymap::{overrides, sequence};
use rune::{Chord, ChordKey, ChordMod, Key, KeyBindings, KeyEvent, KeyPlatform, KeySequence, Keymap, TextEdit, Tx};

use self::cache::entries;
use crate::change_settings;
use crate::host::SettingsHost;

/// Reserved capture id for the single-chord terminal leader key (`Settings::terminal_leader_key`).
pub const LEADER_KEY_ID: &str = "terminal.leaderKey";

/// Whether `chord` carries a shortcut modifier suitable for a terminal leader prefix.
/// Disallows bare and Shift-only keys so normal terminal typing can never be locked out.
fn has_leader_modifier(chord: Chord) -> bool {
    chord.has(ChordMod::Primary)
        || chord.has(ChordMod::Ctrl)
        || chord.has(ChordMod::Alt)
        || chord.has(ChordMod::Super)
        || chord.has(ChordMod::Hyper)
}

#[derive(Default)]
pub struct State {
    pub filter: TextEdit,
    pub capture: Capture,
}

/// Recording a shortcut (`KeybindCaptureState`, `keybinds/machine.ts`). Each pressed key saves
/// the shortcut at once.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum Capture {
    #[default]
    Idle,
    /// Idle, and this command's row was just saved: it offers + to add a key (`idle.recent`).
    Saved(String),
    /// The next key becomes command `id`'s shortcut, added to `prefix`: the strokes it has, from +.
    Recording { id: String, prefix: Vec<Chord> },
}

/// What happens to a recording (`KeybindCaptureEvent`); the driver classifies a pressed key.
pub enum Event {
    /// A row's shortcut button.
    Toggled(String),
    /// + on a row: the next key is added to `chord`, the row's shortcut.
    Extended { id: String, chord: Vec<Chord> },
    /// Focus went to a text field, or the page went away: typing there is no shortcut.
    Cancelled,
    Unbind(String),
    Reset,
    Escape,
    Backspace,
    /// A key with the titles of the commands its chord would clash with.
    Stroke { chord: Chord, taken: Vec<String> },
}

/// What a transition asks of the page (`KeybindCaptureEffect`).
pub enum Effect {
    Bind { id: String, spec: String },
    Reset,
    Conflict { keys: String, titles: Vec<String> },
}

impl Capture {
    /// The command recording, by id (`selectCapturingKeybind`).
    pub fn recording(&self) -> Option<&str> {
        match self {
            Self::Recording { id, .. } => Some(id),
            _ => None,
        }
    }

    /// The strokes the key being recorded adds to (`selectCapturePrefix`).
    fn prefix(&self) -> &[Chord] {
        match self {
            Self::Recording { prefix, .. } => prefix,
            _ => &[],
        }
    }

    /// `transitionKeybindCapture`.
    pub fn step(&mut self, event: Event) -> Vec<Effect> {
        let recording = self.recording().map(str::to_owned);
        match (event, recording) {
            (Event::Unbind(id), _) => {
                *self = Self::Idle;
                vec![Effect::Bind { id, spec: "none".into() }]
            }
            (Event::Reset, _) => {
                *self = Self::Idle;
                vec![Effect::Reset]
            }
            (Event::Toggled(id), Some(now)) if now == id => {
                *self = Self::Idle;
                Vec::new()
            }
            (Event::Toggled(id), _) => {
                *self = Self::Recording { id, prefix: Vec::new() };
                Vec::new()
            }
            (Event::Extended { id, chord }, _) => {
                *self = Self::Recording { id, prefix: chord };
                Vec::new()
            }
            (_, None) => Vec::new(),
            (Event::Cancelled | Event::Escape, Some(_)) => {
                *self = Self::Idle;
                Vec::new()
            }
            // With nothing before it, Backspace removes the shortcut; otherwise it drops the key being added.
            (Event::Backspace, Some(id)) => {
                let mut prefix = self.prefix().to_vec();
                if prefix.pop().is_none() {
                    *self = Self::Idle;
                    return vec![Effect::Bind { id, spec: "none".into() }];
                }
                *self = Self::Recording { id, prefix };
                Vec::new()
            }
            (Event::Stroke { chord, taken }, Some(id)) => {
                if id == LEADER_KEY_ID {
                    if !has_leader_modifier(chord) {
                        return Vec::new();
                    }
                    *self = Self::Idle;
                    return vec![Effect::Bind { id, spec: chord.to_string() }];
                }
                let mut strokes = self.prefix().to_vec();
                strokes.push(chord);
                // A clashing key keeps recording, so the next press tries again.
                if !taken.is_empty() {
                    return vec![Effect::Conflict { keys: sequence::label(&strokes), titles: taken }];
                }
                let Ok(seq) = KeySequence::from_chords(strokes) else {
                    return Vec::new();
                };
                *self = Self::Saved(id.clone());
                vec![Effect::Bind { id, spec: seq.to_string() }]
            }
        }
    }
}

/// Steps the recording and carries out what it asks.
fn dispatch(s: &mut dyn SettingsHost, event: Event) {
    let effects = s.settings_pages_mut().shortcuts.capture.step(event);
    for effect in effects {
        match effect {
            Effect::Bind { id, spec } => bind(s, &id, &spec),
            Effect::Reset => reset(s),
            Effect::Conflict { keys, titles } => s.toast_say(
                t!("settings.shortcuts.conflict.title").into(),
                t!("settings.shortcuts.conflict.description", keybind = keys, titles = titles.join(", ")),
            ),
        }
    }
}

fn start_capture(s: &mut dyn SettingsHost, event: Event, tx: &mut Tx) {
    tx.instant();
    dispatch(s, event);
    let pages = s.settings_pages_mut();
    pages.shortcuts.filter.focused = false;
    pages.find.query.focused = false;
}

fn unbind_shortcut(s: &mut dyn SettingsHost, id: &str, tx: &mut Tx) {
    tx.instant();
    dispatch(s, Event::Unbind(id.to_owned()));
}

fn reset_button_pressed(s: &mut dyn SettingsHost, _tx: &mut Tx) {
    dispatch(s, Event::Reset);
}

/// Saves `spec` as command `id`'s keys and puts it to work.
pub fn bind(s: &mut dyn SettingsHost, id: &str, spec: &str) {
    if id == LEADER_KEY_ID {
        let next = (!spec.is_empty() && !spec.eq_ignore_ascii_case("none")).then(|| spec.to_owned());
        change_settings(s, |x| {
            x.terminal_leader_key = next;
        });
        return;
    }
    let (id, spec) = (id.to_owned(), spec.to_owned());
    change_settings(s, |x| {
        x.keybinds.insert(id, spec);
    });
    overrides::apply(&s.settings().keybinds);
}

pub fn reset(s: &mut dyn SettingsHost) {
    s.settings_pages_mut().shortcuts.capture = Capture::Idle;
    change_settings(s, |x| {
        x.keybinds.clear();
        x.terminal_leader_key = None;
    });
    overrides::apply(&s.settings().keybinds);
    s.toast_say(t!("settings.shortcuts.reset.toast.title").into(), t!("settings.shortcuts.reset.toast.description").into());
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
    let primary = if mac { m.cmd || m.logo } else { m.cmd || m.ctrl };
    if primary {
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
    Some(chord)
}

/// Captures keys while recording a shortcut before Rune's built-in focus traversal (`Tab`,
/// `Shift+Tab`, `Option+Tab`, `F6`) and button `Space` activation consume them.
pub(crate) fn preview_key(s: &mut dyn SettingsHost, ev: &KeyEvent, tx: &mut Tx) -> bool {
    if s.settings_pages().page != super::Page::Shortcuts
        || s.settings_pages().shortcuts.capture.recording().is_none()
    {
        return false;
    }
    key(s, ev, tx)
}

/// The recording's keys (`transitionKeybindCapture`), and typing on the page into its search.
pub fn key(s: &mut dyn SettingsHost, ev: &KeyEvent, tx: &mut Tx) -> bool {
    if s.settings_pages().page != super::Page::Shortcuts {
        return false;
    }
    // A text field, such as the search box, gets its keys; typing there ends the recording (`keybinds.tsx:377-378`).
    let editing = s.settings_pages().shortcuts.filter.focused
        || s.settings_pages().find.query.focused
        || tx.text_focused();
    if editing {
        if s.settings_pages().shortcuts.capture.recording().is_some() {
            tx.instant();
            dispatch(s, Event::Cancelled);
        }
        return false;
    }
    let Some(id) = s.settings_pages().shortcuts.capture.recording().map(str::to_owned) else { return false };
    if tx.key_repeat() {
        return true;
    }
    tx.instant();
    let bare = !(ev.mods.cmd || ev.mods.ctrl || ev.mods.alt || ev.mods.shift || ev.mods.logo);
    let event = match &ev.key {
        Key::Escape => Event::Escape,
        Key::Backspace | Key::Delete if bare => Event::Backspace,
        Key::Modifier { .. } => return true,
        _ => {
            let Some(chord) = chord_of(ev, tx) else { return true };
            // Terminal leader key is a prefix inside the terminal and may intentionally reuse any
            // single chord without conflicting with app shortcuts.
            if id == LEADER_KEY_ID {
                if !has_leader_modifier(chord) {
                    return true;
                }
                dispatch(s, Event::Stroke { chord, taken: Vec::new() });
                return true;
            }
            // Exact duplicates and prefix clashes via `rune::Keymap` (`replace_action_bindings` +
            // `detect_conflicts`): one starts the other, so the shorter would run before the longer.
            let mut strokes = s.settings_pages().shortcuts.capture.prefix().to_vec();
            strokes.push(chord);
            let Ok(candidate) = KeySequence::from_chords(strokes) else { return true };
            let list = entries(s);
            let mut km = Keymap::new();
            for e in list.iter() {
                km.push_alternatives(e.bindings.clone(), e.id.as_str());
            }
            km.replace_action_bindings(&id, KeyBindings::from(candidate));
            let bindings = km.bindings();
            let mut taken: Vec<String> = Vec::new();
            for conflict in km.detect_conflicts() {
                let other_id = match (bindings[conflict.first].action(), bindings[conflict.second].action()) {
                    (Some(a), Some(b)) if a == id && b != id => b,
                    (Some(a), Some(b)) if b == id && a != id => a,
                    _ => continue,
                };
                if let Some(entry) = list.iter().find(|e| e.id == other_id)
                    && !taken.contains(&entry.title)
                {
                    taken.push(entry.title.clone());
                }
            }
            Event::Stroke { chord, taken }
        }
    };
    dispatch(s, event);
    true
}

/// Runs a palette command the user bound in Settings (one with no row in the keymap table).
pub fn run_bound(s: &mut dyn SettingsHost, ev: &KeyEvent, tx: &mut Tx) -> bool {
    let Some((id, _)) = overrides::commands().into_iter().find(|(_, k)| k.matches_tx(ev, tx)) else { return false };
    if !s.has_command(&id) {
        return false;
    }
    tx.instant();
    s.run_command(&id, tx);
    true
}
