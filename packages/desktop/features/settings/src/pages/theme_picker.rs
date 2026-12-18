//! Redesigned Settings > Appearance > Theme picker with 5-band swatches, search filter, and
//! live hover/keyboard theme preview (`packages/app/src/settings/appearance/theme-picker-machine.ts`,
//! `theme-picker.tsx`, `theme-picker.css`, `opencode#67752`).

use opencode_i18n::t;
use opencode_ui::focus::FocusExt;
use opencode_ui::palette::{Elevate as _, Pal};
use opencode_ui::popover;
use opencode_ui::theme_swatch;
use opencode_ui::themes;
use rune::{
    Align, Color, Cursor, El, EscapeBand, Key, KeyEvent, Side, TextEdit, TextStyle, Transition, Tx,
    col, el, icon, row, rule, text,
};
use rune_theme_opencode::icons as ic;

use super::projects::{contains_fold, lower_query};
use crate::host::SettingsHost;

mod machine;

pub use self::machine::{Effect, Event, NavDir, NavSource, Preview, State};

/// Overlay stack identifier for the floating theme picker popover.
pub const OVERLAY_ID: &str = "dialog.settings.theme_picker";
/// Element key of the trigger button anchored by the floating popover.
pub const TRIGGER_KEY: &str = "settings-theme-select";
/// Element key of the popover's search input.
pub const INPUT_KEY: &str = "settings-theme-picker-input";

const TRIGGER_TEXT: TextStyle = TextStyle::new(13.0, 530.0).lh(16.0).tracking(-0.04);
const OPTION_TEXT: TextStyle = TextStyle::new(13.0, 440.0).lh(16.0).tracking(-0.04);

fn theme_matches(theme: &themes::Info, query_lower: &str) -> bool {
    query_lower.is_empty()
        || contains_fold(&theme.name, query_lower)
        || contains_fold(&theme.id, query_lower)
}

fn theme_matches_query(query: &str, id: &str) -> bool {
    let trimmed = lower_query(query);
    themes::all()
        .iter()
        .any(|t| t.id == id && theme_matches(t, &trimmed))
}

/// Resolves the next active theme id for keyboard navigation (`machine::resolve_nav`) in a single
/// pass without cloning every matching theme id into a temporary `Vec<String>`.
fn next_nav_theme_id(direction: NavDir, active_id: &str, query: &str) -> Option<String> {
    let trimmed = lower_query(query);
    let list = themes::all();
    let mut matches = list
        .iter()
        .filter(|t| theme_matches(t, &trimmed))
        .map(|t| t.id.as_str());
    let picked = match direction {
        NavDir::First => matches.next(),
        NavDir::Last => matches.next_back(),
        NavDir::Next => {
            let first = matches.next()?;
            if first == active_id || matches.any(|id| id == active_id) {
                Some(matches.next().unwrap_or(first))
            } else {
                Some(first)
            }
        }
        NavDir::Prev => {
            let mut prev = matches.next()?;
            if prev == active_id {
                Some(matches.next_back().unwrap_or(prev))
            } else {
                for id in matches {
                    if id == active_id {
                        break;
                    }
                    prev = id;
                }
                Some(prev)
            }
        }
    };
    picked.map(str::to_owned)
}

/// Theme ids filtered by case-insensitive substring match on name or id.
fn filtered_theme_ids(query: &str) -> Vec<String> {
    let trimmed = lower_query(query);
    let list = themes::all();
    if trimmed.is_empty() {
        return list.iter().map(|t| t.id.clone()).collect();
    }
    list.iter()
        .filter(|t| theme_matches(t, &trimmed))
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
            Effect::OverlayOpened => {
                host.refresh_custom_themes();
                host.on_overlay_opened(OVERLAY_ID, Some(TRIGGER_KEY.to_owned()))
            }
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
    let due = match &host.settings_pages().theme_picker {
        State::Open { preview, .. } => preview.next_due(),
        State::Closed => None,
    };
    let Some(due) = due else {
        return false;
    };
    if now + 1e-6 < due {
        tx.wake_at(due);
        return false;
    }
    let before = host
        .settings_pages()
        .theme_picker
        .preview_id()
        .map(str::to_owned);
    dispatch(host, Event::Tick { now }, tx);
    let after = host
        .settings_pages()
        .theme_picker
        .preview_id()
        .map(str::to_owned);
    if before != after {
        tx.instant();
        true
    } else {
        false
    }
}

/// Handles keyboard navigation while the theme picker popover is open.
pub fn key(host: &mut dyn SettingsHost, ev: &KeyEvent, tx: &mut Tx) -> bool {
    let State::Open {
        query, active_id, ..
    } = &host.settings_pages().theme_picker
    else {
        return false;
    };
    let no_mod = !(ev.mods.shift || ev.mods.ctrl || ev.mods.alt || ev.mods.cmd);
    let nav = match &ev.key {
        Key::Down if no_mod => Some(NavDir::Next),
        Key::Up if no_mod => Some(NavDir::Prev),
        Key::Home if no_mod && query.text.is_empty() => Some(NavDir::First),
        Key::End if no_mod && query.text.is_empty() => Some(NavDir::Last),
        _ => None,
    };
    if let Some(direction) = nav {
        // `machine::step` only passes `filtered_ids` to `resolve_nav`, so a single resolved id
        // preserves exact wrapping and fallback without cloning every matching theme id.
        let filtered_ids: Vec<String> = next_nav_theme_id(direction, active_id, &query.text)
            .into_iter()
            .collect();
        tx.instant();
        dispatch(
            host,
            Event::KeyboardNav {
                direction,
                filtered_ids,
            },
            tx,
        );
        return true;
    }
    match &ev.key {
        Key::Enter if no_mod => {
            let commit = (!active_id.is_empty() && theme_matches_query(&query.text, active_id))
                .then(|| active_id.clone());
            if let Some(id) = commit {
                tx.instant();
                dispatch(host, Event::Committed { id }, tx);
            }
            true
        }
        Key::Escape | Key::Tab => {
            tx.instant();
            dispatch(
                host,
                Event::Closed {
                    restore_focus: true,
                },
                tx,
            );
            true
        }
        _ => false,
    }
}

#[inline(never)]
fn trigger_shell(p: &Pal, open: bool, committed_id: &str, committed_name: &str) -> El {
    let swatch = theme_swatch::resolve(committed_id, p.dark, p);
    row()
        .key(TRIGGER_KEY)
        .role("combobox")
        .label_static(t!("settings.general.row.theme.title"))
        .a11y_value(committed_name)
        .has_popup(rune::HasPopup::Listbox)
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
        .child(theme_swatch::view(p, swatch))
        .child(
            text(committed_name.to_owned())
                .font(TRIGGER_TEXT)
                .color(p.text)
                .truncate(),
        )
        .child(opencode_ui::style::turn_icon(
            icon(&ic::CHEVRON_DOWN, 14.0).color(p.icon_muted).ml(-2.0),
            if open { std::f32::consts::PI } else { 0.0 },
        ))
}

/// Compact inline trigger button with 5-band swatch, committed theme name, and chevron.
pub fn trigger<H: SettingsHost + 'static>(
    s: &H,
    p: &Pal,
    committed_id: &str,
    committed_name: &str,
) -> El {
    let open = s.settings_pages().theme_picker.is_open();
    let id_for_open = committed_id.to_owned();
    let mut btn = trigger_shell(p, open, committed_id, committed_name).on_press(
        move |s: &mut H, tx: &mut Tx| {
            tx.instant();
            if s.settings_pages().theme_picker.is_open() {
                dispatch(
                    s,
                    Event::Closed {
                        restore_focus: false,
                    },
                    tx,
                );
            } else {
                dispatch(
                    s,
                    Event::Opened {
                        committed_id: id_for_open.clone(),
                    },
                    tx,
                );
            }
        },
    );
    if let Some((scrim, placed)) = popover_portals(s, p) {
        btn = btn
            .portal(opencode_ui::portal::POPOVERS, scrim)
            .portal(opencode_ui::portal::POPOVERS, placed);
    }
    btn
}

struct PortalHooks<'a> {
    wire_input: &'a dyn Fn(El) -> El,
    wire_clear: &'a dyn Fn(El) -> El,
    wire_option: &'a dyn Fn(El, String) -> El,
    wrap_scroll: &'a dyn Fn(El, El) -> El,
    wire_surface: &'a dyn Fn(El) -> El,
    make_scrim: &'a dyn Fn() -> El,
}

#[inline(never)]
fn popover_portals_inner(
    s: &dyn SettingsHost,
    p: &Pal,
    hooks: &PortalHooks<'_>,
) -> Option<(El, El)> {
    let State::Open {
        query, active_id, ..
    } = &s.settings_pages().theme_picker
    else {
        return None;
    };
    let themes_all = themes::all();
    let committed_id = themes_all
        .get(themes::index(&s.settings().theme))
        .map_or(themes::DEFAULT, |t| t.id.as_str());
    let trimmed = lower_query(&query.text);
    let filtered: Vec<_> = if trimmed.is_empty() {
        themes_all.iter().collect()
    } else {
        themes_all
            .iter()
            .filter(|t| theme_matches(t, &trimmed))
            .collect()
    };
    let has_query = !query.text.is_empty();

    let mut input = popover::search_field(
        p,
        INPUT_KEY,
        query,
        t!("settings.appearance.theme.search"),
    );
    if !active_id.is_empty() && filtered.iter().any(|t| t.id.as_str() == active_id.as_str()) {
        input = input.active_descendant(option_key(active_id));
    }
    let input = (hooks.wire_input)(input);

    let clear = has_query.then(|| {
        (hooks.wire_clear)(
            el().key("settings-theme-picker-clear")
                .role("button")
                .label_static(t!("settings.appearance.theme.clear"))
                .size(24.0, 24.0)
                .center()
                .radius(4.0)
                .cursor(Cursor::Pointer)
                .focus_default(p)
                .hover_group_focus()
                .child(
                    icon(&ic::CLOSE, 14.0)
                        .color(p.icon_faint)
                        .group_color(p.icon),
                ),
        )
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
        for theme in &filtered {
            let id = theme.id.as_str();
            let selected = id == committed_id;
            let active = id == active_id.as_str();
            let swatch = theme_swatch::resolve(id, p.dark, p);
            let opt = (hooks.wire_option)(
                row()
                    .key(option_key(id))
                    .role("option")
                    .label(theme.name.clone())
                    .checked(selected)
                    .w_full()
                    .h(28.0)
                    .px(8.0)
                    .gap(8.0)
                    .center_y()
                    .justify_between()
                    .radius(4.0)
                    .fill(if active { p.hover } else { Color::TRANSPARENT }),
                theme.id.clone(),
            )
            .child(
                row()
                    .grow(1.0)
                    .shrink()
                    .min_w(0.0)
                    .center_y()
                    .gap(10.0)
                    .child(theme_swatch::view(p, swatch))
                    .child(
                        text(theme.name.clone())
                            .font(OPTION_TEXT)
                            .color(p.text)
                            .truncate(),
                    ),
            )
            .child(
                el().size(16.0, 16.0)
                    .center()
                    .children(selected.then(|| icon(&ic::CHECK, 14.0).color(p.icon_muted))),
            );
            list = list.child(opt);
        }
        // Matches `<MenuScroll>` in `packages/app/src/settings/appearance/theme-picker.tsx`.
        (hooks.wrap_scroll)(col().w_full().max_h(312.0).shrink().min_h(0.0), list)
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

    let surface = (hooks.wire_surface)(
        col()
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
            .escape_band(EscapeBand::POPOVER),
    )
    .child(inner);

    let scrim = (hooks.make_scrim)();
    let placed = surface
        .anchored_fit(TRIGGER_KEY, Side::Bottom, Align::End, 6.0)
        .anchored_round();
    Some((scrim, placed))
}

/// Dismiss scrim and anchored theme picker listbox portaled into `opencode_ui::portal::POPOVERS`.
fn popover_portals<H: SettingsHost + 'static>(s: &H, p: &Pal) -> Option<(El, El)> {
    let wire_input = |input: El| {
        input
            .on_edit_opt(|s: &mut H| s.settings_pages_mut().theme_picker.query_mut())
            .on_input_change(|s: &mut H, tx: &mut Tx| {
                tx.instant();
                let filtered_ids = match &s.settings_pages().theme_picker {
                    State::Open { query, .. } => filtered_theme_ids(&query.text),
                    State::Closed => return,
                };
                dispatch(s, Event::QueryChanged { filtered_ids }, tx);
            })
            .on_input_key(|s: &mut H, ev, tx: &mut Tx| key(s, ev, tx))
    };
    let wire_clear = |btn: El| {
        btn.on_press(|s: &mut H, tx: &mut Tx| {
            tx.instant();
            if let State::Open { query, .. } = &mut s.settings_pages_mut().theme_picker {
                *query = TextEdit::new("");
                query.focused = true;
            }
            dispatch(
                s,
                Event::QueryChanged {
                    filtered_ids: filtered_theme_ids(""),
                },
                tx,
            );
            tx.focus(INPUT_KEY, false);
        })
    };
    let wire_option = |opt: El, id: String| {
        let commit_id = id.clone();
        opt.on_hover_change(move |s: &mut H, inside, tx: &mut Tx| {
            if inside {
                let now = s.clock();
                dispatch(
                    s,
                    Event::PointerMoved {
                        id: id.clone(),
                        now,
                    },
                    tx,
                );
            } else {
                tx.live_only();
            }
        })
        .on_press(move |s: &mut H, tx: &mut Tx| {
            tx.instant();
            dispatch(
                s,
                Event::Committed {
                    id: commit_id.clone(),
                },
                tx,
            );
        })
    };
    let wrap_scroll = |outer: El, list: El| {
        opencode_ui::scroller::scroller("settings-theme-picker-scroll")
            .bar(opencode_ui::scroller::Bar::MenuScroll)
            .build::<H>(p, outer, list)
    };
    let wire_surface = |surface: El| {
        surface
            .on_press(|_: &mut H| {})
            .on_escape(|s: &mut H, tx: &mut Tx| {
                tx.instant();
                dispatch(
                    s,
                    Event::Closed {
                        restore_focus: true,
                    },
                    tx,
                );
            })
    };
    let make_scrim = || {
        crate::dismiss_scrim::<H>("settings-theme-picker-scrim", |s: &mut H, tx: &mut Tx| {
            tx.instant();
            dispatch(
                s,
                Event::Closed {
                    restore_focus: false,
                },
                tx,
            );
        })
    };
    popover_portals_inner(
        s,
        p,
        &PortalHooks {
            wire_input: &wire_input,
            wire_clear: &wire_clear,
            wire_option: &wire_option,
            wrap_scroll: &wrap_scroll,
            wire_surface: &wire_surface,
            make_scrim: &make_scrim,
        },
    )
}
