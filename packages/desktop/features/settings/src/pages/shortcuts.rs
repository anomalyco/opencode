//! Settings › Shortcuts (`settings/keybinds/keybinds.tsx`, `keybinds/machine.ts`): every command
//! by group (General, Session, Navigation, Model and agent, Terminal, Prompt), each with its
//! shortcut or Unassigned. Pressing one records the next key: Escape stops, Backspace or Delete
//! alone unbinds, a key another command's shortcut starts with (or that starts with it) is refused
//! with a toast naming it, any other becomes the command's. The row just saved offers + to add a
//! key, up to four: a chord such as Ctrl+K Ctrl+C (opencode#64395). Unbind clears it while
//! recording; Reset to defaults clears every change.

mod cache;

use opencode_i18n::t;
use opencode_ui::focus::FocusExt;
use opencode_ui::keymap::{Section, overrides, sequence};
use rune::{Chord, ChordKey, ChordMod, El, Key, KeyBindings, KeyEvent, KeyPlatform, KeySequence, Keymap, TextEdit, TextStyle, Tx, col, icon, row, text};
use opencode_ui::palette::Pal;
use rune_theme_opencode::icons as ic;

use self::cache::{Entry, cached_entries, entries, section_index};
use super::{filter_field, ghost_button, header_beside, tab_no_results};
use crate::change_settings;
use crate::host::SettingsHost;

const TITLE: TextStyle = TextStyle::new(13.0, 440.0).lh(16.0).tracking(-0.04);
const DESC: TextStyle = TextStyle::new(13.0, 440.0).lh(18.0).tracking(-0.04);
const KEYS: TextStyle = TextStyle::new(13.0, 530.0).lh(16.0).tracking(-0.04);
const KEYS_BUTTON: TextStyle = KEYS.features("\"tnum\"");
const UNASSIGNED: TextStyle = TITLE.features("\"tnum\"");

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

#[derive(Hash)]
enum SectionCapture<'a> {
    None,
    Saved(&'a str),
    Recording(&'a str, &'a [Chord]),
}

enum SectionRows<'a> {
    All(&'a [Entry]),
    Filtered(Vec<&'a Entry>),
}

impl SectionRows<'_> {
    fn is_empty(&self) -> bool {
        match self {
            Self::All(s) => s.is_empty(),
            Self::Filtered(v) => v.is_empty(),
        }
    }

    fn len(&self) -> usize {
        match self {
            Self::All(s) => s.len(),
            Self::Filtered(v) => v.len(),
        }
    }

    fn contains_id(&self, id: &str) -> bool {
        match self {
            Self::All(s) => s.iter().any(|e| e.id == id),
            Self::Filtered(v) => v.iter().any(|e| e.id == id),
        }
    }
}

fn build_shortcut_row<H: SettingsHost + 'static>(
    p: &Pal,
    capture: &Capture,
    revealed_in_section: Option<(&str, bool)>,
    ruled: bool,
    e: &Entry,
) -> El {
    let r = row()
        .key(format!("setting-shortcut-{}", e.id))
        .w_full()
        .gap(16.0)
        .center_y()
        .pb(if ruled { 16.0 } else { 0.0 })
        .mb(if ruled { 16.0 } else { 0.0 })
        .border_sides([0.0, 0.0, if ruled { 0.5 } else { 0.0 }, 0.0], p.border)
        .border_layout()
        .child(text(e.title.clone()).font(TITLE).color(p.text).grow(1.0).shrink().min_w(0.0).truncate().help_when_truncated(e.title.clone()).help_above())
        .child(controls::<H>(p, capture, e));
    let lit = revealed_in_section.and_then(|(id, on)| (id == e.id).then_some(on));
    super::revealed(p, lit, 20.0, r)
}

fn build_section_card<H: SettingsHost + 'static>(
    p: &Pal,
    title: &str,
    rows: &SectionRows<'_>,
    capture: &Capture,
    revealed_in_section: Option<(&str, bool)>,
) -> El {
    let n = rows.len();
    let mut card = col()
        .key(format!("settings-shortcuts-{title}"))
        .w_full()
        .padding(20.0)
        .radius(6.0)
        .fill(p.layer1)
        .box_shadow(Pal::ring_in(p.border_muted));
    match rows {
        SectionRows::All(slice) => {
            for (i, e) in slice.iter().enumerate() {
                card = card.child(build_shortcut_row::<H>(p, capture, revealed_in_section, i + 1 < n, e));
            }
        }
        SectionRows::Filtered(list) => {
            for (i, e) in list.iter().enumerate() {
                card = card.child(build_shortcut_row::<H>(p, capture, revealed_in_section, i + 1 < n, e));
            }
        }
    }
    // Omit outer `.key(...)`: `rune::memo` keys this section with `settings-shortcuts-section-{title}`.
    col()
        .w_full()
        .gap(16.0)
        .child(text(title.to_owned()).font(super::NAME).color(p.text))
        .child(card)
}

pub fn view<H: SettingsHost + 'static>(s: &H, p: &Pal) -> El {
    let st = &s.settings_pages().shortcuts;
    let query = st.filter.text.trim().to_owned();
    let cached = cached_entries(s);
    let capture = &st.capture;
    let reveal = crate::search::reveal_stamp(s);
    let pal = super::pal_key(p);
    let font_epoch = rune::text::font_epoch();
    let changed = !s.settings().keybinds.is_empty() || s.settings().terminal_leader_key.is_some();
    let reset = ghost_button::<H>(p, "settings-shortcuts-reset", t!("settings.shortcuts.reset.button"), None, false, changed, reset_button_pressed);
    let head = col()
        .w_full()
        .gap(24.0)
        .child(header_beside(p, t!("settings.shortcuts.title"), t!("settings.shortcuts.description"), reset))
        .child(filter_field::<H>(p, "settings-shortcuts-search", t!("settings.shortcuts.search.placeholder"), &st.filter, |st| &mut st.shortcuts.filter));
    let mut body = col().key("settings-shortcuts").w_full().gap(32.0);
    let mut any = false;
    if let Some(leader_card) = leader_section::<H>(s, p, &query) {
        any = true;
        body = body.child(leader_card);
    }
    for section in Section::ALL {
        let idx = section_index(section);
        let (start, end) = cached.sections[idx];
        let slice = &cached.entries[start..end];
        let rows = if query.is_empty() {
            SectionRows::All(slice)
        } else {
            SectionRows::Filtered(
                slice
                    .iter()
                    .filter(|e| {
                        opencode_search::model_search::score(&query, &[&e.title]).is_some()
                            || e.bindings.sequences().iter().any(|seq| opencode_search::model_search::score(&query, &[&label(seq.chords())]).is_some())
                    })
                    .collect(),
            )
        };
        if rows.is_empty() {
            continue;
        }
        any = true;
        let capture_for_section = match capture {
            Capture::Idle => SectionCapture::None,
            Capture::Saved(id) if rows.contains_id(id) => SectionCapture::Saved(id.as_str()),
            Capture::Recording { id, prefix } if rows.contains_id(id) => SectionCapture::Recording(id.as_str(), prefix.as_slice()),
            _ => SectionCapture::None,
        };
        let revealed_in_section = reveal.and_then(|(target, lit)| {
            let id = target.strip_prefix("shortcut-")?;
            rows.contains_id(id).then_some((id, lit))
        });
        let title = section.title();
        let memo_key = format!("settings-shortcuts-section-{title}");
        let version = (
            idx as u8,
            query.as_str(),
            capture_for_section,
            revealed_in_section,
            cached.overrides_ver,
            cached.catalog_digest,
            pal,
            font_epoch,
            cached.locale,
        );
        body = body.child(rune::memo(memo_key, version, || {
            build_section_card::<H>(p, title, &rows, capture, revealed_in_section)
        }));
    }
    if !any && !query.is_empty() {
        body = body.child(tab_no_results(p, "settings-shortcuts-empty", &query));
    }
    super::page(p, "settings-shortcuts-page", head, body)
}

fn controls<H: SettingsHost + 'static>(p: &Pal, capture: &Capture, e: &Entry) -> El {
    use opencode_ui::keycap::{self, Size as KeycapSize, Tone as KeycapTone};
    let recording = capture.recording() == Some(e.id.as_str());
    let prefix = if recording { label(capture.prefix()) } else { String::new() };
    let first = e.first();
    let keys = label(first);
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
        let caps = sequence::caps(first);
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
        .on_press(move |s: &mut H, tx: &mut Tx| start_capture(s, Event::Toggled(id.clone()), tx))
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
            .on_press(move |s: &mut H, tx: &mut Tx| unbind_shortcut(s, &id, tx))
            .child(text(t!("settings.shortcuts.unbind")).font(KEYS).color(p.danger))
    });
    // The row just saved offers + while its shortcut has room for another key (`extendable`).
    let extendable = *capture == Capture::Saved(e.id.clone()) && !first.is_empty() && first.len() < sequence::MAX_STROKES;
    let (id, chord) = (e.id.clone(), first.to_vec());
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
            .on_press(move |s: &mut H, tx: &mut Tx| start_capture(s, Event::Extended { id: id.clone(), chord: chord.clone() }, tx))
            .child(icon(&ic::PLUS, 16.0).color(p.muted))
    });
    row().gap(4.0).center_y().child(row().gap(4.0).center_y().children(unbind).child(button)).children(add)
}

fn leader_section<H: SettingsHost + 'static>(s: &H, p: &Pal, query: &str) -> Option<El> {
    let title = t!("rune.settings.shortcuts.leader.title");
    let description = t!("rune.settings.shortcuts.leader.description");
    let off = t!("rune.settings.shortcuts.leader.off");
    let chord = s.settings().terminal_leader_key();
    let keys = chord.map(|c| label(&[c])).unwrap_or_default();
    if !query.is_empty() {
        let matched = opencode_search::model_search::score(query, &[title]).is_some()
            || opencode_search::model_search::score(query, &[description]).is_some()
            || opencode_search::model_search::score(query, &["leader terminal prefix"]).is_some()
            || (!keys.is_empty() && opencode_search::model_search::score(query, &[&keys]).is_some())
            || (keys.is_empty() && opencode_search::model_search::score(query, &[off]).is_some());
        if !matched {
            return None;
        }
    }
    let info = col()
        .gap(4.0)
        .grow(1.0)
        .shrink()
        .min_w(0.0)
        .child(text(title.to_owned()).font(KEYS).color(p.text).wrap())
        .child(text(description.to_owned()).font(DESC).color(p.muted).wrap());
    let r = row()
        .key("setting-terminal-leader-key")
        .w_full()
        .gap(16.0)
        .center_y()
        .child(info)
        .child(leader_controls(s, p, title, chord, &keys));
    let card = col()
        .key("settings-shortcuts-terminal-leader")
        .w_full()
        .padding(20.0)
        .radius(6.0)
        .fill(p.layer1)
        .box_shadow(Pal::ring_in(p.border_muted))
        .child(super::revealable(s, p, "terminal-leader-key", 20.0, r));
    Some(super::section(p, "settings-shortcuts-section-leader", None, card))
}

fn leader_controls<H: SettingsHost + 'static>(s: &H, p: &Pal, title: &str, chord: Option<Chord>, keys: &str) -> El {
    use opencode_ui::keycap::{self, Size as KeycapSize, Tone as KeycapTone};
    let recording = s.settings_pages().shortcuts.capture.recording() == Some(LEADER_KEY_ID);
    let (a11y_words, content, compact_pad) = if recording {
        let w = t!("settings.shortcuts.pressKeys").to_owned();
        (w.clone(), text(w).font(KEYS_BUTTON).color(p.text), false)
    } else if let Some(c) = chord {
        let caps = sequence::caps(&[c]);
        (keys.to_owned(), keycap::chord(p, &caps, KeycapSize::Md, KeycapTone::Row), true)
    } else {
        let w = t!("rune.settings.shortcuts.leader.off").to_owned();
        (w.clone(), text(w).font(UNASSIGNED).color(p.muted), false)
    };
    let button = row()
        .key("shortcut-button-terminal-leader-key")
        .role("button")
        .label(format!("{title}: {a11y_words}"))
        .expanded(recording)
        .h(26.0)
        .px(if compact_pad { 4.0 } else { 9.0 })
        .center_y()
        .radius(6.0)
        .focus_default(p)
        .fill(if recording { p.pressed } else { rune::Color::TRANSPARENT })
        .hover(if recording { p.pressed } else { p.hover })
        .press(p.pressed)
        .on_press(|s: &mut H, tx: &mut Tx| start_capture(s, Event::Toggled(LEADER_KEY_ID.into()), tx))
        .child(content);
    let clear = (recording && chord.is_some()).then(|| {
        row()
            .key("shortcut-clear-terminal-leader-key")
            .role("button")
            .label_static(t!("rune.settings.shortcuts.leader.clear"))
            .h(24.0)
            .px(9.0)
            .center_y()
            .radius(4.0)
            .focus_default(p)
            .hover(p.danger_bg)
            .press(p.pressed)
            .on_press(|s: &mut H, tx: &mut Tx| unbind_shortcut(s, LEADER_KEY_ID, tx))
            .child(text(t!("rune.settings.shortcuts.leader.clear")).font(KEYS).color(p.danger))
    });
    row().gap(4.0).center_y().children(clear).child(button)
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
