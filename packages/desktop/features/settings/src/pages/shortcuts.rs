//! Settings › Shortcuts (`settings/keybinds/keybinds.tsx`, `keybinds/machine.ts`): every command
//! by group (General, Session, Navigation, Model and agent, Terminal, Prompt), each with its
//! shortcut or Unassigned. Pressing one records the next key: Escape stops, Backspace or Delete
//! alone unbinds, a key another command's shortcut starts with (or that starts with it) is refused
//! with a toast naming it, any other becomes the command's. The row just saved offers + to add a
//! key, up to four: a chord such as Ctrl+K Ctrl+C (opencode#64395). Unbind clears it while
//! recording; Reset to defaults clears every change.

use opencode_i18n::t;
use opencode_ui::focus::FocusExt;
use opencode_ui::keymap::{Section, all, overrides, sequence};
use rune::{Chord, ChordKey, ChordMod, El, Key, KeyEvent, KeyPlatform, Keybind, TextEdit, TextStyle, Tx, col, icon, row, text};
use opencode_ui::palette::Pal;
use rune_theme_opencode::icons as ic;

use super::{filter_field, ghost_button, header_beside, tab_no_results};
use crate::change_settings;
use crate::host::SettingsHost;

const TITLE: TextStyle = TextStyle::new(13.0, 440.0).lh(16.0).tracking(-0.04);
const KEYS: TextStyle = TextStyle::new(13.0, 530.0).lh(16.0).tracking(-0.04);
const KEYS_BUTTON: TextStyle = KEYS.features("\"tnum\"");
const UNASSIGNED: TextStyle = TITLE.features("\"tnum\"");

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
                let mut strokes = self.prefix().to_vec();
                strokes.push(chord);
                // A clashing key keeps recording, so the next press tries again.
                if !taken.is_empty() {
                    return vec![Effect::Conflict { keys: sequence::label(&strokes), titles: taken }];
                }
                *self = Self::Saved(id.clone());
                vec![Effect::Bind { id, spec: sequence::spec(&strokes) }]
            }
        }
    }
}

struct Entry {
    id: String,
    title: String,
    section: Section,
    /// Every combo of its keybind as strokes: one for a plain shortcut, more for a chord.
    chords: Vec<Vec<Chord>>,
    /// The combo its row shows (`firstCombo`); empty when it has none.
    first: Vec<Chord>,
}

impl Entry {
    fn new(id: String, title: String, section: Section, keybind: &Keybind, bound: &[sequence::Bound]) -> Self {
        let mine = bound.iter().filter(|b| b.id == id);
        let first = mine.clone().find(|b| b.first).map(|b| b.strokes.clone()).or_else(|| keybind.chords().first().map(|c| vec![*c])).unwrap_or_default();
        let chords = keybind.chords().iter().map(|c| vec![*c]).chain(mine.map(|b| b.strokes.clone())).collect();
        Self { id, title, section, chords, first }
    }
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

fn entries(s: &dyn SettingsHost) -> Vec<Entry> {
    let bound = sequence::all();
    let mut out: Vec<Entry> = all()
        .iter()
        .filter(|b| b.listed)
        .map(|b| Entry::new(b.id.to_owned(), b.title(), b.section, &b.bind.keybind(), &bound))
        .collect();
    for c in s.commands_catalog() {
        if c.has_keys || out.iter().any(|e| e.id == c.id) {
            continue;
        }
        let stored = overrides::command(c.id);
        // What official lists, not what its code means to (`keybinds.tsx:171-185` with
        // `command.tsx:367-376`): the list is read from the persisted command catalog, which keeps
        // `follows` but not `hidden`, so a hidden command is listed (the updater's Check for
        // Updates) and one that follows another's keybind isn't (the browser's Close browser tab),
        // unless the user has bound it itself. Upstream's `if (opt.hidden) continue` over the
        // catalog never fires: if upstream starts persisting `hidden`, skip hidden ones here too.
        if c.follows.is_some() && stored.is_none() {
            continue;
        }
        let keybind = stored.as_deref().cloned().or_else(|| c.chord.map(Keybind::from)).unwrap_or_default();
        let section = c.section.unwrap_or_else(|| group_for(c.id));
        out.push(Entry::new(c.id.to_owned(), c.title, section, &keybind, &bound));
    }
    out
}

/// A shortcut as its row writes it (`formatKeybind`): "Ctrl+Shift+T", "Ctrl+K Ctrl+C", "".
fn label(strokes: &[Chord]) -> String {
    sequence::label(strokes)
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

fn toggle_capture(s: &mut dyn SettingsHost, id: &str, tx: &mut Tx) {
    tx.instant();
    dispatch(s, Event::Toggled(id.to_owned()));
    let pages = s.settings_pages_mut();
    pages.shortcuts.filter.focused = false;
    pages.find.query.focused = false;
}

/// + on the row just saved: its next key joins the shortcut it has.
fn extend_capture(s: &mut dyn SettingsHost, id: &str, chord: Vec<Chord>, tx: &mut Tx) {
    tx.instant();
    dispatch(s, Event::Extended { id: id.to_owned(), chord });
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

pub fn view<H: SettingsHost + 'static>(s: &H, p: &Pal) -> El {
    let st = &s.settings_pages().shortcuts;
    let query = st.filter.text.trim().to_owned();
    let list = entries(s);
    let changed = !s.settings().keybinds.is_empty();
    let reset = ghost_button::<H>(p, "settings-shortcuts-reset", t!("settings.shortcuts.reset.button"), None, false, changed, reset_button_pressed);
    let head = col()
        .w_full()
        .gap(24.0)
        .child(header_beside(p, t!("settings.shortcuts.title"), t!("settings.shortcuts.description"), reset))
        .child(filter_field::<H>(p, "settings-shortcuts-search", t!("settings.shortcuts.search.placeholder"), &st.filter, |st| &mut st.shortcuts.filter));
    let mut body = col().key("settings-shortcuts").w_full().gap(32.0);
    let mut any = false;
    for section in Section::ALL {
        let mut rows: Vec<&Entry> = list
            .iter()
            .filter(|e| e.section == section)
            .filter(|e| {
                query.is_empty()
                    || opencode_search::model_search::score(&query, &[&e.title]).is_some()
                    || e.chords.iter().any(|c| opencode_search::model_search::score(&query, &[&label(c)]).is_some())
            })
            .collect();
        if rows.is_empty() {
            continue;
        }
        any = true;
        rows.sort_by(|a, b| rune::text::compare_names(&a.title, &b.title).then_with(|| a.id.cmp(&b.id)));
        let n = rows.len();
        let mut card = col()
            .key(format!("settings-shortcuts-{}", section.title()))
            .w_full()
            .padding(20.0)
            .radius(6.0)
            .fill(p.layer1)
            .box_shadow(Pal::ring_in(p.border_muted));
        for (i, e) in rows.into_iter().enumerate() {
            let target = format!("shortcut-{}", e.id);
            let ruled = i + 1 < n;
            let r = row()
                .key(format!("setting-{target}"))
                .w_full()
                .gap(16.0)
                .center_y()
                .pb(if ruled { 16.0 } else { 0.0 })
                .mb(if ruled { 16.0 } else { 0.0 })
                .border_sides([0.0, 0.0, if ruled { 0.5 } else { 0.0 }, 0.0], p.border)
                .border_layout()
                .child(text(e.title.clone()).font(TITLE).color(p.text).grow(1.0).shrink().min_w(0.0).truncate().help_when_truncated(e.title.clone()).help_above())
                .child(controls(s, p, e));
            card = card.child(super::revealable(s, p, &target, 20.0, r));
        }
        body = body.child(super::section(p, &format!("settings-shortcuts-section-{}", section.title()), Some(section.title()), card));
    }
    if !any && !query.is_empty() {
        body = body.child(tab_no_results(p, "settings-shortcuts-empty", &query));
    }
    super::page(p, "settings-shortcuts-page", head, body)
}

fn controls<H: SettingsHost + 'static>(s: &H, p: &Pal, e: &Entry) -> El {
    use opencode_ui::keycap::{self, Size as KeycapSize, Tone as KeycapTone};
    let capture = &s.settings_pages().shortcuts.capture;
    let recording = capture.recording() == Some(e.id.as_str());
    let prefix = if recording { label(capture.prefix()) } else { String::new() };
    let keys = label(&e.first);
    let (a11y_words, content, compact_pad) = if recording && !prefix.is_empty() {
        let caps = sequence::caps(capture.prefix());
        let el = row()
            .gap(5.0)
            .center_y()
            .child(keycap::chord(p, &caps, KeycapSize::Md, KeycapTone::Selected))
            .child(text("…").font(KEYS_BUTTON).color(p.muted));
        (format!("{prefix} …"), el, true)
    } else if recording {
        let w = t!("settings.shortcuts.pressKeys").to_owned();
        (w.clone(), text(w).font(KEYS_BUTTON).color(p.text), false)
    } else if keys.is_empty() {
        let w = t!("settings.shortcuts.unassigned").to_owned();
        (w.clone(), text(w).font(UNASSIGNED).color(p.muted), false)
    } else {
        let caps = sequence::caps(&e.first);
        (keys.clone(), keycap::chord(p, &caps, KeycapSize::Md, KeycapTone::Row), true)
    };
    let id = e.id.clone();
    let button = row()
        .key(format!("shortcut-button-{}", e.id))
        .role("button")
        .label(format!("{}: {a11y_words}", e.title))
        .expanded(recording)
        .h(26.0)
        .px(if compact_pad { 4.0 } else { 9.0 })
        .center_y()
        .radius(6.0)
        .focus_default(p)
        .fill(if recording { p.pressed } else { rune::Color::TRANSPARENT })
        .hover(if recording { p.pressed } else { p.hover })
        .press(p.pressed)
        .on_press_tx(move |s: &mut H, tx: &mut Tx| toggle_capture(s, &id, tx))
        .child(content);
    let id = e.id.clone();
    let unbind = (recording && !keys.is_empty() && prefix.is_empty()).then(|| {
        row()
            .key("shortcut-unbind")
            .role("button")
            .label_static(t!("settings.shortcuts.unbind"))
            .h(24.0)
            .px(9.0)
            .center_y()
            .radius(4.0)
            .focus_default(p)
            .hover(p.danger_bg)
            .press(p.pressed)
            .on_press_tx(move |s: &mut H, tx: &mut Tx| unbind_shortcut(s, &id, tx))
            .child(text(t!("settings.shortcuts.unbind")).font(KEYS).color(p.danger))
    });
    // The row just saved offers + while its shortcut has room for another key (`extendable`).
    let extendable = *capture == Capture::Saved(e.id.clone()) && !e.first.is_empty() && e.first.len() < sequence::MAX_STROKES;
    let (id, chord) = (e.id.clone(), e.first.clone());
    let add = extendable.then(|| {
        row()
            .key(format!("shortcut-add-key-{}", e.id))
            .role("button")
            .label_static(t!("settings.shortcuts.addKey"))
            .w(24.0)
            .h(24.0)
            .center()
            .radius(4.0)
            .focus_default(p)
            .hover(p.hover)
            .press(p.pressed)
            .on_press_tx(move |s: &mut H, tx: &mut Tx| extend_capture(s, &id, chord.clone(), tx))
            .child(icon(&ic::PLUS, 16.0).color(p.muted))
    });
    row().gap(4.0).center_y().child(row().gap(4.0).center_y().children(unbind).child(button)).children(add)
}

/// Saves `spec` as command `id`'s keys and puts it to work.
pub fn bind(s: &mut dyn SettingsHost, id: &str, spec: &str) {
    let (id, spec) = (id.to_owned(), spec.to_owned());
    change_settings(s, |x| {
        x.keybinds.insert(id, spec);
    });
    overrides::apply(&s.settings().keybinds);
}

pub fn reset(s: &mut dyn SettingsHost) {
    s.settings_pages_mut().shortcuts.capture = Capture::Idle;
    change_settings(s, |x| x.keybinds.clear());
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
            let c = if c == ' ' { ' ' } else { tx.key_base().filter(|b| b.is_ascii() && !b.is_whitespace()).unwrap_or(c) };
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
    let Some(id) = s.settings_pages().shortcuts.capture.recording().map(str::to_owned) else { return type_to_search(s, ev, tx) };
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
            // The commands the chord would clash with (`conflicts`): one starts the other, so the
            // shorter would run before the longer could finish.
            let mut strokes = s.settings_pages().shortcuts.capture.prefix().to_vec();
            strokes.push(chord);
            let mut taken: Vec<String> = Vec::new();
            for e in entries(s) {
                if e.id != id && e.chords.iter().any(|c| sequence::clashes(&strokes, c)) && !taken.contains(&e.title) {
                    taken.push(e.title);
                }
            }
            Event::Stroke { chord, taken }
        }
    };
    dispatch(s, event);
    true
}

fn type_to_search(s: &mut dyn SettingsHost, ev: &KeyEvent, tx: &mut Tx) -> bool {
    let Key::Text(t) = &ev.key else { return false };
    if ev.mods.cmd || ev.mods.ctrl || ev.mods.alt || ev.mods.logo || t.trim().is_empty() || tx.focused().is_some() {
        return false;
    }
    tx.instant();
    let f = &mut s.settings_pages_mut().shortcuts.filter;
    let text = format!("{}{t}", f.text);
    *f = TextEdit::new(&text);
    f.focused = true;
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
