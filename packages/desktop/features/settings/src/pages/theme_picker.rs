//! Redesigned Settings > Appearance > Theme picker with 5-band swatches, search filter, and
//! live hover/keyboard theme preview (`packages/app/src/settings/appearance/theme-picker-machine.ts`,
//! `theme-picker.tsx`, `theme-picker.css`, `opencode#67752`).

use opencode_i18n::t;
use opencode_ui::focus::FocusExt;
use opencode_ui::palette::{Elevate as _, Pal};
use opencode_ui::popover;
use opencode_ui::theme_swatch;
use opencode_ui::themes;
use rune::{Align, Color, Cursor, El, EscapeBand, Key, KeyEvent, Side, TextEdit, TextStyle, Transition, Tx, col, el, icon, row, rule, text};
use rune_theme_opencode::icons as ic;

use crate::host::SettingsHost;

/// Overlay stack identifier for the floating theme picker popover.
pub const OVERLAY_ID: &str = "dialog.settings.theme_picker";
/// Element key of the trigger button anchored by the floating popover.
pub const TRIGGER_KEY: &str = "settings-theme-select";
/// Element key of the popover's search input.
pub const INPUT_KEY: &str = "settings-theme-picker-input";

/// `HOVER_WARMUP_MS = 180` (`theme-picker-machine.ts:1`).
const HOVER_WARMUP_SECS: f64 = 0.180;
/// `HOVER_SETTLE_MS = 35` (`theme-picker-machine.ts:3`).
const HOVER_SETTLE_SECS: f64 = 0.035;

const TRIGGER_TEXT: TextStyle = TextStyle::new(13.0, 530.0).lh(16.0).tracking(-0.04);
const OPTION_TEXT: TextStyle = TextStyle::new(13.0, 440.0).lh(16.0).tracking(-0.04);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NavSource {
    Init,
    Keyboard,
    Pointer,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NavDir {
    Next,
    Prev,
    First,
    Last,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub enum Preview {
    #[default]
    Idle,
    Warming { id: String, attempt: u64, due: f64 },
    Active { id: String, settling: Option<(String, u64, f64)> },
}

impl Preview {
    fn next_due(&self) -> Option<f64> {
        match self {
            Self::Idle => None,
            Self::Warming { due, .. } => Some(*due),
            Self::Active { settling, .. } => settling.as_ref().map(|(_, _, due)| *due),
        }
    }
}

/// Explicit state machine matching `ThemePickerState` (`theme-picker-machine.ts:16-24`).
#[derive(Default)]
pub enum State {
    #[default]
    Closed,
    Open {
        query: TextEdit,
        active_id: String,
        nav_source: NavSource,
        preview: Preview,
    },
}

pub enum Event {
    Opened { committed_id: String },
    Closed { restore_focus: bool },
    QueryChanged { filtered_ids: Vec<String> },
    KeyboardNav { direction: NavDir, filtered_ids: Vec<String> },
    PointerMoved { id: String, now: f64 },
    Tick { now: f64 },
    Committed { id: String },
    Disposed,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Effect {
    WakeAt(f64),
    ThemeSelect(String),
    FocusInput,
    FocusTrigger,
    ScrollIntoView(String),
    OverlayOpened,
    OverlayClosed,
}

impl State {
    pub fn is_open(&self) -> bool {
        matches!(self, Self::Open { .. })
    }

    /// Currently previewed theme id, if hover warmup/settle or keyboard nav activated one.
    pub fn preview_id(&self) -> Option<&str> {
        match self {
            Self::Open { preview: Preview::Active { id, .. }, .. } => Some(id.as_str()),
            _ => None,
        }
    }

    pub fn blur(&mut self) {
        if let Self::Open { query, .. } = self {
            query.focused = false;
        }
    }

    pub(crate) fn query_mut(&mut self) -> Option<&mut TextEdit> {
        match self {
            Self::Open { query, .. } => Some(query),
            Self::Closed => None,
        }
    }

    pub fn step(&mut self, event: Event) -> Vec<Effect> {
        match event {
            Event::Opened { committed_id } => {
                let was_open = self.is_open();
                let mut query = TextEdit::new("");
                query.focused = true;
                let scroll = committed_id.clone();
                *self = Self::Open {
                    query,
                    active_id: committed_id,
                    nav_source: NavSource::Init,
                    preview: Preview::Idle,
                };
                let mut eff = Vec::new();
                if !was_open {
                    eff.push(Effect::OverlayOpened);
                }
                eff.push(Effect::FocusInput);
                eff.push(Effect::ScrollIntoView(scroll));
                eff
            }
            Event::Committed { id } => {
                let was_open = self.is_open();
                *self = Self::Closed;
                let mut eff = vec![Effect::ThemeSelect(id)];
                if was_open {
                    eff.push(Effect::OverlayClosed);
                    eff.push(Effect::FocusTrigger);
                }
                eff
            }
            Event::Closed { restore_focus } => {
                if !self.is_open() {
                    return Vec::new();
                }
                *self = Self::Closed;
                let mut eff = vec![Effect::OverlayClosed];
                if restore_focus {
                    eff.push(Effect::FocusTrigger);
                }
                eff
            }
            Event::Disposed => {
                if !self.is_open() {
                    return Vec::new();
                }
                *self = Self::Closed;
                vec![Effect::OverlayClosed]
            }
            Event::QueryChanged { filtered_ids } => {
                let Self::Open { active_id, preview, .. } = self else { return Vec::new() };
                if filtered_ids.is_empty() {
                    active_id.clear();
                    *preview = Preview::Idle;
                    return Vec::new();
                }
                if !filtered_ids.iter().any(|x| x == active_id) {
                    *active_id = filtered_ids[0].clone();
                }
                match preview {
                    Preview::Idle => {}
                    Preview::Warming { id, .. } => {
                        if !filtered_ids.iter().any(|x| x == id) {
                            *preview = Preview::Idle;
                        }
                    }
                    Preview::Active { id, settling } => {
                        if !filtered_ids.iter().any(|x| x == id) {
                            *preview = Preview::Active { id: active_id.clone(), settling: None };
                        } else if settling.as_ref().is_some_and(|(sid, _, _)| !filtered_ids.iter().any(|x| x == sid)) {
                            *settling = None;
                        }
                    }
                }
                Vec::new()
            }
            Event::KeyboardNav { direction, filtered_ids } => {
                let Self::Open { active_id, nav_source, preview, .. } = self else { return Vec::new() };
                if filtered_ids.is_empty() {
                    return Vec::new();
                }
                let next_id = resolve_nav(direction, active_id, &filtered_ids);
                *active_id = next_id.clone();
                *nav_source = NavSource::Keyboard;
                *preview = Preview::Active { id: next_id.clone(), settling: None };
                vec![Effect::ScrollIntoView(next_id)]
            }
            Event::PointerMoved { id, now } => {
                let Self::Open { active_id, nav_source, preview, .. } = self else { return Vec::new() };
                *active_id = id.clone();
                *nav_source = NavSource::Pointer;
                match preview {
                    Preview::Idle => {
                        let due = now + HOVER_WARMUP_SECS;
                        *preview = Preview::Warming { id, attempt: 1, due };
                        vec![Effect::WakeAt(due)]
                    }
                    Preview::Warming { id: wid, attempt, due } => {
                        if *wid == id {
                            return Vec::new();
                        }
                        let next_attempt = *attempt + 1;
                        let next_due = now + HOVER_WARMUP_SECS;
                        *wid = id;
                        *attempt = next_attempt;
                        *due = next_due;
                        vec![Effect::WakeAt(next_due)]
                    }
                    Preview::Active { id: aid, settling } => {
                        if settling.as_ref().is_some_and(|(sid, _, _)| *sid == id) {
                            return Vec::new();
                        }
                        if *aid == id {
                            *settling = None;
                            return Vec::new();
                        }
                        let next_attempt = settling.as_ref().map_or(1, |(_, a, _)| a + 1);
                        let next_due = now + HOVER_SETTLE_SECS;
                        *settling = Some((id, next_attempt, next_due));
                        vec![Effect::WakeAt(next_due)]
                    }
                }
            }
            Event::Tick { now } => {
                let Self::Open { preview, .. } = self else { return Vec::new() };
                match preview {
                    Preview::Warming { id, due, .. } if now + 1e-6 >= *due => {
                        let target = id.clone();
                        *preview = Preview::Active { id: target, settling: None };
                        Vec::new()
                    }
                    Preview::Active { id, settling } => {
                        if let Some((sid, _, due)) = settling.as_ref()
                            && now + 1e-6 >= *due
                        {
                            *id = sid.clone();
                            *settling = None;
                            return Vec::new();
                        }
                        preview.next_due().map(Effect::WakeAt).into_iter().collect()
                    }
                    _ => preview.next_due().map(Effect::WakeAt).into_iter().collect(),
                }
            }
        }
    }
}

fn resolve_nav(dir: NavDir, active_id: &str, ids: &[String]) -> String {
    let len = ids.len();
    match dir {
        NavDir::First => ids[0].clone(),
        NavDir::Last => ids[len - 1].clone(),
        NavDir::Next | NavDir::Prev => {
            let idx = ids.iter().position(|x| x == active_id);
            match idx {
                None => if dir == NavDir::Next { ids[0].clone() } else { ids[len - 1].clone() },
                Some(i) => {
                    let next = if dir == NavDir::Next { (i + 1) % len } else { (i + len - 1) % len };
                    ids[next].clone()
                }
            }
        }
    }
}

/// Theme ids filtered by case-insensitive substring match on name or id.
fn filtered_theme_ids(query: &str) -> Vec<String> {
    let trimmed = query.trim().to_lowercase();
    let list = themes::all();
    if trimmed.is_empty() {
        return list.iter().map(|t| t.id.clone()).collect();
    }
    list.iter()
        .filter(|t| t.name.to_lowercase().contains(&trimmed) || t.id.to_lowercase().contains(&trimmed))
        .map(|t| t.id.clone())
        .collect()
}

fn option_key(id: &str) -> String {
    format!("settings-theme-opt-{id}")
}

pub fn dispatch(host: &mut dyn SettingsHost, event: Event, tx: &mut Tx) {
    let effects = host.settings_pages_mut().theme_picker.step(event);
    for eff in effects {
        match eff {
            Effect::WakeAt(due) => tx.wake_at(due),
            Effect::ThemeSelect(id) => host.set_theme(&id, tx),
            Effect::FocusInput => tx.focus(INPUT_KEY, false),
            Effect::FocusTrigger => tx.focus(TRIGGER_KEY, true),
            Effect::ScrollIntoView(id) => tx.scroll_into_view(option_key(&id)),
            Effect::OverlayOpened => host.on_overlay_opened(OVERLAY_ID, Some(TRIGGER_KEY.to_owned())),
            Effect::OverlayClosed => host.on_overlay_closed(OVERLAY_ID),
        }
    }
}

/// Closes the picker without restoring focus (used when leaving Appearance or closing Settings).
pub fn dispose(host: &mut dyn SettingsHost) {
    if !host.settings_pages().theme_picker.is_open() {
        return;
    }
    let mut tx = Tx::default();
    dispatch(host, Event::Disposed, &mut tx);
}

/// Advances hover warmup / settle timers so live theme previews apply smoothly.
pub fn poll(host: &mut dyn SettingsHost, now: f64, tx: &mut Tx) -> bool {
    let before = host.settings_pages().theme_picker.preview_id().map(str::to_owned);
    let has_timer = match &host.settings_pages().theme_picker {
        State::Open { preview, .. } => preview.next_due().is_some(),
        State::Closed => false,
    };
    if !has_timer {
        return false;
    }
    dispatch(host, Event::Tick { now }, tx);
    let after = host.settings_pages().theme_picker.preview_id().map(str::to_owned);
    if before != after {
        tx.instant();
        true
    } else {
        false
    }
}

/// Handles keyboard navigation while the theme picker popover is open.
pub fn key(host: &mut dyn SettingsHost, ev: &KeyEvent, tx: &mut Tx) -> bool {
    let State::Open { query, active_id, .. } = &host.settings_pages().theme_picker else {
        return false;
    };
    let q = query.text.clone();
    let active = active_id.clone();
    let no_mod = !(ev.mods.shift || ev.mods.ctrl || ev.mods.alt || ev.mods.cmd);
    match &ev.key {
        Key::Down if no_mod => {
            tx.instant();
            dispatch(host, Event::KeyboardNav { direction: NavDir::Next, filtered_ids: filtered_theme_ids(&q) }, tx);
            true
        }
        Key::Up if no_mod => {
            tx.instant();
            dispatch(host, Event::KeyboardNav { direction: NavDir::Prev, filtered_ids: filtered_theme_ids(&q) }, tx);
            true
        }
        Key::Home if no_mod && q.is_empty() => {
            tx.instant();
            dispatch(host, Event::KeyboardNav { direction: NavDir::First, filtered_ids: filtered_theme_ids(&q) }, tx);
            true
        }
        Key::End if no_mod && q.is_empty() => {
            tx.instant();
            dispatch(host, Event::KeyboardNav { direction: NavDir::Last, filtered_ids: filtered_theme_ids(&q) }, tx);
            true
        }
        Key::Enter if no_mod => {
            let flat = filtered_theme_ids(&q);
            if !active.is_empty() && flat.iter().any(|x| x == &active) {
                tx.instant();
                dispatch(host, Event::Committed { id: active }, tx);
            }
            true
        }
        Key::Escape | Key::Tab => {
            tx.instant();
            dispatch(host, Event::Closed { restore_focus: true }, tx);
            true
        }
        _ => false,
    }
}

/// Compact inline trigger button with 5-band swatch, committed theme name, and chevron.
pub fn trigger<H: SettingsHost + 'static>(s: &H, p: &Pal, committed_id: &str, committed_name: &str) -> El {
    let open = s.settings_pages().theme_picker.is_open();
    let swatch = theme_swatch::resolve(committed_id, p.dark, p);
    let id_for_open = committed_id.to_owned();
    let mut btn = row()
        .key(TRIGGER_KEY)
        .role("button")
        .label_static(t!("settings.general.row.theme.title"))
        .expanded(open)
        .h(28.0)
        .pl(8.0)
        .pr(4.0)
        .gap(8.0)
        .center_y()
        .radius(6.0)
        .cursor(Cursor::Pointer)
        .focus_default(p)
        .fill(if open { p.hover } else { Color::TRANSPARENT })
        .hover(p.hover)
        .press(if open { p.hover } else { p.pressed })
        .on_press_tx(move |s: &mut H, tx: &mut Tx| {
            tx.instant();
            if s.settings_pages().theme_picker.is_open() {
                dispatch(s, Event::Closed { restore_focus: false }, tx);
            } else {
                dispatch(s, Event::Opened { committed_id: id_for_open.clone() }, tx);
            }
        })
        .child(theme_swatch::view(p, swatch))
        .child(text(committed_name.to_owned()).font(TRIGGER_TEXT).color(p.text).truncate())
        .child(
            icon(&ic::CHEVRON_DOWN, 14.0)
                .color(p.icon_muted)
                .ml(-2.0)
                .rotate(if open { std::f32::consts::PI } else { 0.0 }),
        );
    if let Some((scrim, placed)) = popover_portals(s, p) {
        btn = btn
            .portal(opencode_ui::portal::POPOVERS, scrim)
            .portal(opencode_ui::portal::POPOVERS, placed);
    }
    btn
}

/// Dismiss scrim and anchored theme picker listbox portaled into `opencode_ui::portal::POPOVERS`.
fn popover_portals<H: SettingsHost + 'static>(s: &H, p: &Pal) -> Option<(El, El)> {
    let State::Open { query, active_id, .. } = &s.settings_pages().theme_picker else {
        return None;
    };
    let themes_all = themes::all();
    let committed_id = themes_all
        .get(themes::index(&s.settings().theme))
        .map_or(themes::DEFAULT, |t| t.id.as_str())
        .to_owned();
    let filtered = filtered_theme_ids(&query.text);
    let has_query = !query.text.is_empty();

    let input = popover::search_field(p, INPUT_KEY, query, t!("settings.appearance.theme.search"))
        .on_edit_opt(|s: &mut H| s.settings_pages_mut().theme_picker.query_mut())
        .on_input_change(|s: &mut H, tx: &mut Tx| {
            tx.instant();
            let q = match &s.settings_pages().theme_picker {
                State::Open { query, .. } => query.text.clone(),
                State::Closed => return,
            };
            dispatch(s, Event::QueryChanged { filtered_ids: filtered_theme_ids(&q) }, tx);
        })
        .on_input_key(|s: &mut H, ev, tx: &mut Tx| key(s, ev, tx));

    let clear = has_query.then(|| {
        el().key("settings-theme-picker-clear")
            .role("button")
            .label_static(t!("settings.appearance.theme.clear"))
            .size(24.0, 24.0)
            .center()
            .radius(4.0)
            .cursor(Cursor::Pointer)
            .focus_default(p)
            .hover_group_focus()
            .on_press_tx(|s: &mut H, tx: &mut Tx| {
                tx.instant();
                if let State::Open { query, .. } = &mut s.settings_pages_mut().theme_picker {
                    *query = TextEdit::new("");
                    query.focused = true;
                }
                dispatch(s, Event::QueryChanged { filtered_ids: filtered_theme_ids("") }, tx);
                tx.focus(INPUT_KEY, false);
            })
            .child(icon(&ic::CLOSE, 14.0).color(p.icon_faint).group_color(p.icon))
    });

    let search_row = row()
        .key("settings-theme-picker-search")
        .w_full()
        .h(32.0)
        .pl(12.0)
        .pr(8.0)
        .gap(8.0)
        .center_y()
        .child(icon(&ic::MAGNIFYING_GLASS, 14.0).color(p.icon_muted))
        .child(input)
        .children(clear);

    let body = if filtered.is_empty() {
        row()
            .key("settings-theme-picker-empty")
            .role("status")
            .h(36.0)
            .mx(4.0)
            .px(8.0)
            .center_y()
            .child(text(t!("palette.empty")).font(OPTION_TEXT).color(p.faint))
    } else {
        let mut list = col().w_full().padding(4.0);
        for id in &filtered {
            let name = themes_all
                .iter()
                .find(|t| &t.id == id)
                .map_or_else(|| id.clone(), |t| t.name.clone());
            let selected = *id == committed_id;
            let active = *id == *active_id;
            let swatch = theme_swatch::resolve(id, p.dark, p);
            let hover_id = id.clone();
            let commit_id = id.clone();
            let opt = row()
                .key(option_key(id))
                .role("option")
                .label(name.clone())
                .w_full()
                .h(28.0)
                .px(8.0)
                .gap(8.0)
                .center_y()
                .justify_between()
                .radius(4.0)
                .fill(if active { p.hover } else { Color::TRANSPARENT })
                .on_hover_change(move |s: &mut H, inside, tx: &mut Tx| {
                    if inside {
                        let now = s.clock();
                        dispatch(s, Event::PointerMoved { id: hover_id.clone(), now }, tx);
                    } else {
                        tx.live_only();
                    }
                })
                .on_press_tx(move |s: &mut H, tx: &mut Tx| {
                    tx.instant();
                    dispatch(s, Event::Committed { id: commit_id.clone() }, tx);
                })
                .child(
                    row()
                        .grow(1.0)
                        .shrink()
                        .min_w(0.0)
                        .center_y()
                        .gap(10.0)
                        .child(theme_swatch::view(p, swatch))
                        .child(text(name).font(OPTION_TEXT).color(p.text).truncate()),
                )
                .child(
                    el().size(16.0, 16.0)
                        .center()
                        .children(selected.then(|| icon(&ic::CHECK, 14.0).color(p.icon_muted))),
                );
            list = list.child(opt);
        }
        // Matches `<MenuScroll>` in `packages/app/src/settings/appearance/theme-picker.tsx`.
        opencode_ui::scroller::scroller("settings-theme-picker-scroll")
            .bar(opencode_ui::scroller::Bar::MenuScroll)
            .build::<H>(
                p,
                col().w_full().max_h(312.0).shrink().min_h(0.0),
                list,
            )
    };

    // The clip goes on a child: on the surface it would clip the popover's own `p.floating`
    // ring and drop shadows (`packages/app/src/settings/appearance/theme-picker.css`).
    let inner = col()
        .w_full()
        .shrink()
        .min_h(0.0)
        .clip_rounded(8.0)
        .child(search_row)
        .child(rule(0.5, p.border))
        .child(body);

    let surface = col()
        .key("settings-theme-picker-popover")
        .role("listbox")
        .label_static(t!("settings.general.row.theme.title"))
        .w(304.0)
        .radius(8.0)
        .fill(p.layer1)
        .elevate(p.floating)
        .transition(Transition::none())
        .motion(rune::Spring::NONE)
        .instant_changes()
        .on_press(|_: &mut H| {})
        .escape_band(EscapeBand::POPOVER)
        .on_escape(|s: &mut H, tx: &mut Tx| {
            tx.instant();
            dispatch(s, Event::Closed { restore_focus: true }, tx);
        })
        .child(inner);

    let scrim = el()
        .key("settings-theme-picker-scrim")
        .pin(Some(0.0), Some(0.0), Some(0.0), Some(0.0))
        .focusable(false)
        .a11y_hidden()
        .on_press_tx(|s: &mut H, tx: &mut Tx| {
            tx.instant();
            dispatch(s, Event::Closed { restore_focus: false }, tx);
        });

    let placed = surface
        .anchored_fit(TRIGGER_KEY, Side::Bottom, Align::End, 6.0)
        .anchored_round();
    Some((scrim, placed))
}
