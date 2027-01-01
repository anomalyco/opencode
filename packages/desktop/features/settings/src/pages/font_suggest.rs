//! Installed-font suggestions while typing in Appearance's font fields (`opencode#54533`): as a
//! field's text changes, a list of the installed families whose names start with it (typing `hi`
//! lists every installed family starting with "hi") opens anchored under the field, navigable
//! with ↑/↓ and Enter, while the field keeps accepting arbitrary text for a font that is not
//! installed yet. The list draws from Rune's cached system registry
//! (`rune::text::installed_families()`), so no font enumeration is added here; the code and
//! terminal fields suggest monospaced families only, the UI field every family.

use opencode_i18n::t;
use opencode_ui::palette::{Elevate as _, Pal, kit};
use opencode_ui::portal::POPOVERS;
use rune::{Align, Color, El, EscapeBand, Family, Key, KeyEvent, Side, TextEdit, TextStyle, Transition, Tx, col, row, text};
use rune_kit::TextInput;

use crate::host::SettingsHost;
use crate::rows::dismiss_scrim;

/// Overlay stack identifier for the floating suggestion list.
const OVERLAY_ID: &str = "dialog.settings.font_suggest";
/// Element key of the floating suggestion list.
const SURFACE_KEY: &str = "settings-font-suggest";
/// How many matches the list shows; the rest stay reachable by typing more.
const RESULT_CAP: usize = 50;
/// The list's largest height: eight 28 pt rows with the list's padding.
const MAX_H: f32 = 240.0;
/// The list's width, a little wider than the 220 pt field it anchors under.
const WIDTH: f32 = 260.0;
const OPTION_TEXT: TextStyle = TextStyle::new(13.0, 440.0).lh(16.0).tracking(-0.04);

/// Which font field the suggestion list is open for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Field {
    Ui,
    Code,
    Terminal,
}

impl Field {
    /// The element key of the field's input, which the list anchors under.
    fn anchor(self) -> &'static str {
        match self {
            Field::Ui => "settings-ui-font-input",
            Field::Code => "settings-code-font-input",
            Field::Terminal => "settings-terminal-font-input",
        }
    }

    /// The row title naming the list for assistive technology.
    fn title(self) -> &'static str {
        match self {
            Field::Ui => t!("settings.general.row.uiFont.title"),
            Field::Code => t!("settings.general.row.font.title"),
            Field::Terminal => t!("settings.general.row.terminalFont.title"),
        }
    }

    /// Whether the field's faces are fixed-pitch, so the list suggests monospaced families only.
    fn monospace(self) -> bool {
        match self {
            Field::Ui => false,
            Field::Code | Field::Terminal => true,
        }
    }
}

/// The suggestion list's machine: closed, or open under one field with a highlighted row.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum State {
    #[default]
    Closed,
    Open { field: Field, active: usize },
}

impl State {
    /// Whether the list is showing at all.
    pub fn is_open(self) -> bool {
        matches!(self, State::Open { .. })
    }

    /// Whether the list is showing under `field`.
    pub fn is_open_at(self, field: Field) -> bool {
        matches!(self, State::Open { field: open, .. } if open == field)
    }
}

/// What happened to the list.
#[derive(Clone, Copy, Debug)]
pub enum Event {
    /// The text in `field` changed, with `matches` being its installed prefix matches.
    Typed { field: Field, matches: usize },
    /// ↑ or ↓ over the current `matches`.
    Nav { next: bool, matches: usize },
    /// The pointer moved onto the row at `index`.
    Hovered { index: usize },
    /// A row was picked by Enter or a press.
    Picked,
    /// Escape, an outside press, or the field losing focus.
    Dismissed,
    /// Leaving Appearance or closing Settings.
    Disposed,
}

/// What the transition asks its caller to do.
pub enum Effect {
    /// Keep the highlighted row visible.
    Scroll(usize),
    /// The list just opened; register its overlay.
    OverlayOpened(Field),
    /// The list just closed; unregister its overlay.
    OverlayClosed,
}

/// One transition, per the workspace's explicit-state-machine rule: the picked family is written
/// and applied by the pick sites, which own the field's change handler.
impl State {
    pub fn step(&mut self, event: Event) -> Vec<Effect> {
        let open = matches!(self, State::Open { .. });
        match (*self, event) {
            (_, Event::Typed { field, matches: count }) => {
                *self = if count > 0 { State::Open { field, active: 0 } } else { State::Closed };
                overlay_effects(open, self)
            }
            (State::Open { field, active }, Event::Nav { next, matches: count }) if count > 0 => {
                let to = if next { (active + 1).min(count - 1) } else { active.saturating_sub(1) };
                *self = State::Open { field, active: to };
                (to != active).then_some(Effect::Scroll(to)).into_iter().collect()
            }
            (_, Event::Nav { .. }) => vec![],
            (State::Open { field, .. }, Event::Hovered { index }) => {
                *self = State::Open { field, active: index };
                vec![]
            }
            (_, Event::Hovered { .. }) => vec![],
            (State::Open { .. }, Event::Picked) => {
                *self = State::Closed;
                vec![Effect::OverlayClosed]
            }
            (_, Event::Picked) => vec![],
            (State::Open { .. }, Event::Dismissed) => {
                *self = State::Closed;
                vec![Effect::OverlayClosed]
            }
            (_, Event::Dismissed | Event::Disposed) => vec![],
        }
    }
}

/// The open/closed overlay bookkeeping a `Typed` transition implies.
fn overlay_effects(was_open: bool, state: &State) -> Vec<Effect> {
    match (was_open, state) {
        (false, State::Open { field, .. }) => vec![Effect::OverlayOpened(*field)],
        (true, State::Closed) => vec![Effect::OverlayClosed],
        _ => vec![],
    }
}

/// Runs `event` through the pages' suggestion state, applying its overlay bookkeeping.
fn dispatch(host: &mut dyn SettingsHost, event: Event) {
    for effect in host.settings_pages_mut().fonts.suggest.step(event) {
        match effect {
            Effect::OverlayOpened(field) => host.on_overlay_opened(OVERLAY_ID, Some(field.anchor().to_owned())),
            Effect::OverlayClosed => host.on_overlay_closed(OVERLAY_ID),
            Effect::Scroll(_) => {}
        }
    }
}

/// The text currently in `field`, as the list filters it.
fn typed_text(host: &dyn SettingsHost, field: Field) -> String {
    let pages = host.settings_pages();
    match field {
        Field::Ui => pages.fonts.ui.text.clone(),
        Field::Code => pages.fonts.code.text.clone(),
        Field::Terminal => pages.fonts.terminal.text.clone(),
    }
}

/// Writes `name` into `field`, keeping the field focused so typing can go on.
fn write(host: &mut dyn SettingsHost, field: Field, name: &str) {
    let edit = match field {
        Field::Ui => &mut host.settings_pages_mut().fonts.ui,
        Field::Code => &mut host.settings_pages_mut().fonts.code,
        Field::Terminal => &mut host.settings_pages_mut().fonts.terminal,
    };
    *edit = TextEdit::new(name);
    edit.focused = true;
}

/// The installed families whose names start with `query`, case-insensitively, in the registry's
/// own case-insensitive sort; `monospace` narrows the list to fixed-pitch families.
pub fn filtered(query: &str, monospace: bool) -> Vec<&'static str> {
    let trimmed = query.trim();
    if trimmed.is_empty() {
        return vec![];
    }
    rune::text::installed_families()
        .iter()
        .filter(|family| (!monospace || family.monospace()) && starts_with_fold(family.name(), trimmed))
        .map(|family| family.name())
        .take(RESULT_CAP)
        .collect()
}

/// Case-insensitive `starts_with` without building either lowercase: a zero-alloc ASCII byte
/// scan when both sides are ASCII, the Unicode path otherwise (theme_picker's `contains_fold`,
/// narrowed to a prefix).
fn starts_with_fold(name: &str, query: &str) -> bool {
    if name.is_ascii() && query.is_ascii() {
        let (name, query) = (name.as_bytes(), query.as_bytes());
        return name.len() >= query.len() && name[..query.len()].eq_ignore_ascii_case(query);
    }
    name.to_lowercase().starts_with(&query.to_lowercase())
}

/// Case-insensitive equality, the ASCII fast path of the same shape as [`starts_with_fold`].
fn eq_fold(a: &str, b: &str) -> bool {
    a.len() == b.len() && starts_with_fold(a, b)
}

/// Called after a font field's text changed (`ui_changed` and its siblings): opens, refilters, or
/// closes the list under `field`. An exact typed family name keeps the list shut, so a picked
/// name, arriving here through the same change handler, does not reopen it either.
pub fn typed(host: &mut dyn SettingsHost, field: Field, tx: &mut Tx) {
    tx.instant();
    let text = typed_text(host, field);
    let matches = filtered(&text, field.monospace());
    let count = match matches.as_slice() {
        [only] if eq_fold(only, text.trim()) => 0,
        _ => matches.len(),
    };
    dispatch(host, Event::Typed { field, matches: count });
}

/// Closes the list without touching the field (outside press, blur, Escape).
pub fn dismissed(host: &mut dyn SettingsHost, tx: &mut Tx) {
    tx.instant();
    dispatch(host, Event::Dismissed);
}

/// Closes the list when leaving Appearance or closing Settings; no redraw work to do, so this
/// runs without a `Tx`, like `theme_picker::dispose`.
pub fn dispose(host: &mut dyn SettingsHost) {
    if !host.settings_pages().fonts.suggest.is_open() {
        return;
    }
    let closed = host
        .settings_pages_mut()
        .fonts
        .suggest
        .step(Event::Disposed)
        .iter()
        .any(|effect| matches!(effect, Effect::OverlayClosed));
    if closed {
        host.on_overlay_closed(OVERLAY_ID);
    }
}

/// Moves the highlight and keeps it visible.
fn nav(host: &mut dyn SettingsHost, next: bool, field: Field, tx: &mut Tx) {
    let matches = filtered(&typed_text(host, field), field.monospace());
    let count = matches.len();
    if count == 0 {
        return;
    }
    tx.instant();
    for effect in host.settings_pages_mut().fonts.suggest.step(Event::Nav { next, matches: count }) {
        if let Effect::Scroll(index) = effect {
            tx.scroll_into_view(option_key(field, index));
        }
    }
}

/// Applies the picked family: writes its name into the field and runs the field's `change`,
/// which resolves and saves the font the way typed text does.
fn pick(host: &mut dyn SettingsHost, field: Field, name: &str, change: fn(&mut dyn SettingsHost, &mut Tx), tx: &mut Tx) {
    tx.instant();
    dispatch(host, Event::Picked);
    write(host, field, name);
    change(host, tx);
}

/// The highlighted family, if the list's state and the field's text agree on one.
fn active_name(host: &dyn SettingsHost, field: Field, active: usize) -> Option<&'static str> {
    filtered(&typed_text(host, field), field.monospace()).get(active).copied()
}

fn option_key(field: Field, index: usize) -> String {
    format!("{}-opt-{index}", field.anchor())
}

/// Keyboard routing for the field the list is open under: ↑/↓ move the highlight, Enter picks
/// it, Escape dismisses. Everything else reaches the field's own editing; Tab dismisses without
/// being consumed, so focus navigation proceeds.
pub fn key(host: &mut dyn SettingsHost, ev: &KeyEvent, tx: &mut Tx, change: fn(&mut dyn SettingsHost, &mut Tx)) -> bool {
    let State::Open { field, active } = host.settings_pages().fonts.suggest else {
        return false;
    };
    let plain = !(ev.mods.shift || ev.mods.ctrl || ev.mods.alt || ev.mods.cmd);
    match &ev.key {
        Key::Down if plain => {
            nav(host, true, field, tx);
            true
        }
        Key::Up if plain => {
            nav(host, false, field, tx);
            true
        }
        Key::Enter if plain => {
            let Some(name) = active_name(host, field, active) else {
                return false;
            };
            pick(host, field, name, change, tx);
            true
        }
        Key::Escape => {
            dismissed(host, tx);
            true
        }
        Key::Tab => {
            dismissed(host, tx);
            false
        }
        _ => false,
    }
}

/// The dismiss scrim and the anchored list, portaled over the window while the list is open;
/// empty once closed. `change` is the open field's own change handler, which a row press runs
/// the same way Enter does.
fn portals<H: SettingsHost + 'static>(s: &H, p: &Pal, field: Field, change: fn(&mut dyn SettingsHost, &mut Tx)) -> Vec<El> {
    let State::Open { active, .. } = s.settings_pages().fonts.suggest else {
        return vec![];
    };
    let names = filtered(&typed_text(s, field), field.monospace());
    if names.is_empty() {
        return vec![];
    }

    let rows: Vec<El> = names
        .into_iter()
        .enumerate()
        .map(|(index, name)| {
            let mut face = OPTION_TEXT;
            face.family = Family::Named(name);
            let highlight = index == active;
            let hovered = Event::Hovered { index };
            let picked = name.to_owned();
            row()
                .key(option_key(field, index))
                .role("option")
                .label(name.to_owned())
                .w_full()
                .h(28.0)
                .px(8.0)
                .center_y()
                .radius(4.0)
                .fill(if highlight { p.hover } else { Color::TRANSPARENT })
                // Keeps the field focused so a row press neither blurs it nor closes the list
                // before the pick lands.
                .preserve_focus_on_press(true)
                .on_hover_change(move |s: &mut H, inside, tx: &mut Tx| {
                    if inside {
                        tx.instant();
                        s.settings_pages_mut().fonts.suggest.step(hovered);
                    }
                })
                .on_press(move |s: &mut H, tx: &mut Tx| pick(s, field, &picked, change, tx))
                .child(text(name.to_owned()).font(face).color(p.text).truncate())
        })
        .collect();

    let list = col().w_full().padding(4.0).children(rows);
    let body = opencode_ui::scroller::scroller(format!("{SURFACE_KEY}-scroll"))
        .bar(opencode_ui::scroller::Bar::MenuScroll)
        .build::<H>(p, col().w_full().max_h(MAX_H).shrink().min_h(0.0), list);

    // The clip goes on a child: on the surface it would clip its own elevation ring and shadows
    // (theme_picker's surface/inner split).
    let inner = col().w_full().shrink().min_h(0.0).clip_rounded(8.0).child(body);
    let placed = col()
        .key(SURFACE_KEY)
        .role("listbox")
        .label_static(field.title())
        .w(WIDTH)
        .radius(8.0)
        .fill(p.layer1)
        .elevate(p.floating)
        .transition(Transition::none())
        .motion(rune::Spring::NONE)
        .instant_changes()
        .on_press(|_: &mut H| {})
        .escape_band(EscapeBand::POPOVER)
        .on_escape(|s: &mut H, tx: &mut Tx| dismissed(s, tx))
        .child(inner)
        .anchored_fit(field.anchor(), Side::Bottom, Align::Start, 6.0)
        .anchored_round();
    let scrim = dismiss_scrim::<H>("settings-font-suggest-scrim", |s: &mut H, tx: &mut Tx| dismissed(s, tx));
    vec![scrim, placed]
}

/// One of Appearance's font fields (`text_field`/`text_field_with_commit` plus the suggestion
/// list): `TextInput appearance="base"` at 220 pt in its own face, its change handler resolving
/// typed names, the terminal field committing on Enter and blur, and the list portaled over the
/// window while it is open under this field.
#[allow(clippy::too_many_arguments)]
pub fn field<H: SettingsHost + 'static>(
    s: &H,
    p: &Pal,
    field_key: &'static str,
    label: &str,
    placeholder: &str,
    edit: &TextEdit,
    style: TextStyle,
    edit_of: fn(&mut super::State) -> &mut TextEdit,
    change: fn(&mut dyn SettingsHost, &mut Tx),
    commit: Option<fn(&mut dyn SettingsHost, &mut Tx)>,
    which: Field,
) -> El {
    let input = TextInput::new(edit)
        .placeholder(placeholder.to_owned())
        .label(label.to_owned())
        .width(if crate::rows_wrap() { None } else { Some(220.0) })
        .text_style(style)
        .height(28.0)
        .selection_style(p.field_selection)
        .on_edit(move |s: &mut H| edit_of(s.settings_pages_mut()))
        .on_change(move |s: &mut H, tx: &mut Tx| change(s, tx))
        .on_key(move |s: &mut H, ev: &KeyEvent, tx: &mut Tx| key(s, ev, tx, change));
    let built = match commit {
        Some(commit) => input
            .on_submit(move |s: &mut H, tx: &mut Tx| commit(s, tx))
            .on_blur(move |s: &mut H, tx: &mut Tx| {
                dismissed(s, tx);
                commit(s, tx);
            })
            .build(&kit(p)),
        None => input
            .on_blur(|s: &mut H, tx: &mut Tx| dismissed(s, tx))
            .build(&kit(p)),
    };
    let mut built = built.key(field_key.to_owned());
    if s.settings_pages().fonts.suggest.is_open_at(which) {
        for overlay in portals::<H>(s, p, which, change) {
            built = built.portal(POPOVERS, overlay);
        }
    }
    built
}
