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

/// Element key for the shortcuts search bar's Record-keys toggle button (`opencode#63521`).
const RECORD_KEYS_BUTTON_KEY: &str = "settings-shortcuts-record-keys";

/// Whether `chord` carries a shortcut modifier suitable for a terminal leader prefix.
/// Disallows bare and Shift-only keys so normal terminal typing can never be locked out.
fn has_leader_modifier(chord: Chord) -> bool {
    chord.has(ChordMod::Primary)
        || chord.has(ChordMod::Ctrl)
        || chord.has(ChordMod::Alt)
        || chord.has(ChordMod::Super)
        || chord.has(ChordMod::Hyper)
}

/// Whether two chords represent the same physical shortcut on `platform` (e.g. `Primary` equals
/// `Ctrl` on Windows/Linux and `Super` on macOS).
fn chord_matches(a: Chord, b: Chord, platform: KeyPlatform) -> bool {
    if a.key() != b.key() {
        return false;
    }
    let mac = platform == KeyPlatform::Mac;
    let mods = |c: Chord| {
        let ctrl = c.has(ChordMod::Ctrl) || (!mac && c.has(ChordMod::Primary));
        let super_ = c.has(ChordMod::Super) || (mac && c.has(ChordMod::Primary));
        (ctrl, super_, c.has(ChordMod::Alt), c.has(ChordMod::Shift), c.has(ChordMod::Hyper))
    };
    mods(a) == mods(b)
}

/// Whether `sequence` starts with every recorded stroke in `strokes` on the current platform.
fn sequence_starts_with(sequence: &[Chord], strokes: &[Chord]) -> bool {
    if strokes.is_empty() || sequence.len() < strokes.len() {
        return false;
    }
    let platform = KeyPlatform::current();
    strokes
        .iter()
        .zip(sequence.iter())
        .all(|(&a, &b)| chord_matches(a, b, platform))
}

#[derive(Default)]
pub struct State {
    pub filter: TextEdit,
    pub capture: Capture,
}

/// Recording a shortcut (`KeybindCaptureState`, `keybinds/machine.ts`) or recording keys to
/// filter the shortcuts list (`opencode#63521`). Assignment capture and key-search capture are
/// mutually exclusive variants of one explicit state machine.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum Capture {
    #[default]
    Idle,
    /// Idle, and this command's row was just saved: it offers + to add a key (`idle.recent`).
    Saved(String),
    /// The next key becomes command `id`'s shortcut, added to `prefix`: the strokes it has, from +.
    Recording { id: String, prefix: Vec<Chord> },
    /// Read-only key-search capture: pressed chords filter the shortcuts list without executing
    /// or rebinding any command (`opencode#63521`).
    SearchRecord { strokes: Vec<Chord> },
}

/// What happens to a recording (`KeybindCaptureEvent`); the driver classifies a pressed key.
pub enum Event {
    /// A row's shortcut button.
    Toggled(String),
    /// + on a row: the next key is added to `chord`, the row's shortcut.
    Extended { id: String, chord: Vec<Chord> },
    /// The search bar's Record-keys toggle button (`opencode#63521`).
    SearchToggled,
    /// Clear button while recording search keys.
    SearchCleared,
    /// Focus went to a text field, or the page went away: typing there is no shortcut.
    Cancelled,
    Unbind(String),
    Reset,
    Escape,
    Backspace,
    /// A key with the titles of the commands its chord would clash with (empty during search).
    Stroke { chord: Chord, taken: Vec<String> },
}

/// What a transition asks of the page (`KeybindCaptureEffect`).
pub enum Effect {
    Bind { id: String, spec: String },
    Reset,
    Conflict { keys: String, titles: Vec<String> },
    /// Updates the shortcuts text filter (cleared when entering key-search capture, or seeded
    /// with the recorded chord label when stopping key search or clicking a row to rebind it).
    SetFilter(String),
}

impl Capture {
    /// The command recording a new binding, by id (`selectCapturingKeybind`).
    pub fn recording(&self) -> Option<&str> {
        match self {
            Self::Recording { id, .. } => Some(id),
            _ => None,
        }
    }

    /// True while either shortcut-assignment capture or key-search capture is active.
    pub fn is_capturing(&self) -> bool {
        matches!(self, Self::Recording { .. } | Self::SearchRecord { .. })
    }

    /// Recorded key-search strokes while read-only key-search capture is active.
    pub fn search_strokes(&self) -> Option<&[Chord]> {
        match self {
            Self::SearchRecord { strokes } => Some(strokes),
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

    /// Seeds the text filter with the recorded chord label when exiting a non-empty key search.
    fn search_seed(&self) -> Vec<Effect> {
        match self {
            Self::SearchRecord { strokes } if !strokes.is_empty() => {
                vec![Effect::SetFilter(sequence::label(strokes))]
            }
            _ => Vec::new(),
        }
    }

    /// `transitionKeybindCapture`, extended with read-only `SearchRecord` transitions.
    pub fn step(&mut self, event: Event) -> Vec<Effect> {
        match event {
            Event::Unbind(id) => {
                *self = Self::Idle;
                vec![Effect::Bind { id, spec: "none".into() }]
            }
            Event::Reset => {
                *self = Self::Idle;
                vec![Effect::Reset]
            }
            Event::Toggled(id) => match self {
                Self::Recording { id: now, .. } if *now == id => {
                    *self = Self::Idle;
                    Vec::new()
                }
                _ => {
                    let effects = self.search_seed();
                    *self = Self::Recording { id, prefix: Vec::new() };
                    effects
                }
            },
            Event::Extended { id, chord } => {
                let effects = self.search_seed();
                *self = Self::Recording { id, prefix: chord };
                effects
            }
            Event::SearchToggled => match self {
                Self::SearchRecord { .. } => {
                    let effects = self.search_seed();
                    *self = Self::Idle;
                    effects
                }
                _ => {
                    *self = Self::SearchRecord { strokes: Vec::new() };
                    vec![Effect::SetFilter(String::new())]
                }
            },
            Event::SearchCleared => {
                if let Self::SearchRecord { strokes } = self {
                    strokes.clear();
                }
                Vec::new()
            }
            Event::Escape => {
                let effects = self.search_seed();
                if self.is_capturing() {
                    *self = Self::Idle;
                }
                effects
            }
            Event::Cancelled => {
                if self.is_capturing() {
                    *self = Self::Idle;
                }
                Vec::new()
            }
            Event::Backspace => match self {
                // With nothing before it, Backspace removes the shortcut; otherwise it drops the key being added.
                Self::Recording { id, prefix } => {
                    if prefix.pop().is_none() {
                        let id = std::mem::take(id);
                        *self = Self::Idle;
                        return vec![Effect::Bind { id, spec: "none".into() }];
                    }
                    Vec::new()
                }
                Self::SearchRecord { strokes } => {
                    strokes.clear();
                    Vec::new()
                }
                Self::Idle | Self::Saved(_) => Vec::new(),
            },
            Event::Stroke { chord, taken } => match self {
                Self::Recording { id, prefix } => {
                    if id.as_str() == LEADER_KEY_ID {
                        if !has_leader_modifier(chord) {
                            return Vec::new();
                        }
                        let id = std::mem::take(id);
                        *self = Self::Idle;
                        return vec![Effect::Bind { id, spec: chord.to_string() }];
                    }
                    let mut strokes = prefix.clone();
                    strokes.push(chord);
                    // A clashing key keeps recording, so the next press tries again.
                    if !taken.is_empty() {
                        return vec![Effect::Conflict { keys: sequence::label(&strokes), titles: taken }];
                    }
                    let Ok(seq) = KeySequence::from_chords(strokes) else {
                        return Vec::new();
                    };
                    let id = std::mem::take(id);
                    *self = Self::Saved(id.clone());
                    vec![Effect::Bind { id, spec: seq.to_string() }]
                }
                Self::SearchRecord { strokes } => {
                    if strokes.len() >= sequence::MAX_STROKES {
                        strokes.clear();
                    }
                    strokes.push(chord);
                    Vec::new()
                }
                Self::Idle | Self::Saved(_) => Vec::new(),
            },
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
            Effect::SetFilter(text) => {
                let filter = &mut s.settings_pages_mut().shortcuts.filter;
                *filter = TextEdit::new(&text);
                filter.focused = false;
            }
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
    dispatch(s, Event::SearchCleared);
}

fn exit_search_record_to_text(s: &mut dyn SettingsHost, tx: &mut Tx) {
    tx.instant();
    dispatch(s, Event::Cancelled);
    let pages = s.settings_pages_mut();
    pages.find.query.focused = false;
    pages.shortcuts.filter.focused = true;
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

/// Captures keys while recording a shortcut or searching by keys before Rune's built-in focus
/// traversal (`Tab`, `Shift+Tab`, `Option+Tab`, `F6`) and button `Space` activation consume them.
pub(crate) fn preview_key(s: &mut dyn SettingsHost, ev: &KeyEvent, tx: &mut Tx) -> bool {
    if s.settings_pages().page != super::Page::Shortcuts
        || !s.settings_pages().shortcuts.capture.is_capturing()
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
        if s.settings_pages().shortcuts.capture.is_capturing() {
            tx.instant();
            dispatch(s, Event::Cancelled);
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
    let bare = !(ev.mods.cmd || ev.mods.ctrl || ev.mods.alt || ev.mods.shift || ev.mods.logo);
    let event = match &ev.key {
        Key::Escape => Event::Escape,
        Key::Backspace | Key::Delete if bare => Event::Backspace,
        Key::Modifier { .. } => return true,
        _ => {
            let Some(chord) = chord_of(ev, tx) else { return true };
            let Some(id) = s.settings_pages().shortcuts.capture.recording().map(str::to_owned) else {
                // Read-only key-search capture (`Capture::SearchRecord`): record without conflict
                // checks or binding writes.
                dispatch(s, Event::Stroke { chord, taken: Vec::new() });
                return true;
            };
            // Terminal leader key is a prefix inside the terminal and may intentionally reuse any
            // single chord without conflicting with app shortcuts.
            if id == LEADER_KEY_ID {
                if !has_leader_modifier(chord) {
                    return true;
                }
                dispatch(s, Event::Stroke { chord, taken: Vec::new() });
                return true;
            }
            // Ignore bare unmodified Space on the first stroke: `preview_key` intercepts Space
            // ahead of button activation while recording, so a stray press can accidentally bind
            // Space (for example onto the top `btw.ask` entry). Single-letter keys, modified Space
            // chords, and later-stroke Space remain allowed.
            if s.settings_pages().shortcuts.capture.prefix().is_empty()
                && bare
                && !tx.key_modifier_state().hyper()
                && !tx.key_modifier_state().xkb_meta()
                && chord.key() == ChordKey::Char(' ')
            {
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
///
/// Plain and Shift-only printable text keys yield while a text field holds focus (matching
/// `opencode-kernel`'s `find_default_key`, `plugin_host::key`, and `key_sequence`'s
/// `suppress_in_text_field`), so typing never fires a bare custom shortcut such as `Space`.
/// Named keys (`Escape`, `Tab`, `Enter`, `F1`–`F24`, arrows) and modified chords still run.
pub fn run_bound(s: &mut dyn SettingsHost, ev: &KeyEvent, tx: &mut Tx) -> bool {
    let ext = tx.key_modifier_state();
    let plain = !(ev.mods.cmd || ev.mods.ctrl || ev.mods.alt || ev.mods.logo)
        && !ext.hyper()
        && !ext.xkb_meta();
    if plain
        && tx.text_focused()
        && matches!(&ev.key, Key::Text(text) if !text.is_empty() && !text.chars().any(char::is_control))
    {
        return false;
    }
    let Some((id, _)) = overrides::commands().into_iter().find(|(_, k)| k.matches_tx(ev, tx)) else { return false };
    if !s.has_command(&id) {
        return false;
    }
    tx.instant();
    s.run_command(&id, tx);
    true
}
