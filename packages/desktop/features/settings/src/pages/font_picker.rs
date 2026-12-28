//! Searchable combo input + dropdown for Settings › Appearance's UI, Code, and Terminal fonts.
//!
//! Combines an inline `TextInput` (editable for filtering or custom font names, with a trailing
//! dropdown chevron button) and an anchored `opencode_ui::popover` listbox populated lazily from
//! the bundled presets and `rune::text::installed_families()`.

use opencode_i18n::t;
use opencode_ui::focus::FocusExt;
use opencode_ui::palette::{Elevate as _, Pal, kit};
use opencode_ui::popover;
use rune::{
    Align, El, EscapeBand, HasPopup, Key, KeyEvent, Side, TextEdit, TextStyle, Transition, Tx,
    col, icon, row, text,
};
use rune_kit::TextInput;
use rune_theme_opencode::icons as ic;

use crate::host::SettingsHost;
use crate::types::matches_font_name;

use super::appearance;

mod machine;
mod options;

pub use self::machine::{Effect, Event, FontKind, NavDir, State};
use self::options::{
    FontOption, OptionGroup, collect_options, estimate_list_height, find_exact_option, group_key,
    group_title, label_for, match_range, option_key, placeholder_for, resolve_active_id, saved_id,
    saved_text,
};

/// Overlay stack identifier for the active font picker dropdown.
pub const OVERLAY_ID: &str = "dialog.settings.font_picker";

const POPOVER_KEY: &str = "settings-font-picker-popover";
const SCROLL_KEY: &str = "settings-font-picker-scroll";
const LIST_KEY: &str = "settings-font-picker-list";
const SCRIM_KEY: &str = "settings-font-picker-scrim";
const POPOVER_WIDTH: f32 = 260.0;
const POPOVER_MAX_H: f32 = 264.0;
const PAGE_STEP: usize = 8;

const OPTION_TEXT: TextStyle = TextStyle::new(13.0, 440.0).lh(16.0).tracking(-0.04);

pub(crate) fn field_of(pages: &mut super::State, kind: FontKind) -> &mut TextEdit {
    match kind {
        FontKind::Ui => &mut pages.fonts.ui,
        FontKind::Code => &mut pages.fonts.code,
        FontKind::Terminal => &mut pages.fonts.terminal,
    }
}

fn field_ref(pages: &super::State, kind: FontKind) -> &TextEdit {
    match kind {
        FontKind::Ui => &pages.fonts.ui,
        FontKind::Code => &pages.fonts.code,
        FontKind::Terminal => &pages.fonts.terminal,
    }
}

pub(crate) fn sync_field_for_kind(host: &mut dyn SettingsHost, kind: FontKind) {
    let want = saved_text(host.settings(), kind).to_owned();
    let edit = field_of(host.settings_pages_mut(), kind);
    let focused = edit.focused;
    if edit.text != want {
        *edit = TextEdit::new(&want);
        edit.focused = focused;
    }
}

fn filtered_options_for_state(s: &dyn SettingsHost, kind: FontKind) -> Vec<FontOption> {
    let query = if s.settings_pages().font_picker.filter_active() {
        field_ref(s.settings_pages(), kind).text.as_str()
    } else {
        ""
    };
    collect_options(kind, query)
}

pub fn dispatch(host: &mut dyn SettingsHost, event: Event, tx: &mut Tx) {
    let effects = host.settings_pages_mut().font_picker.step(event);
    for eff in effects {
        match eff {
            Effect::FocusInput(kind) => tx.focus(kind.key(), false),
            Effect::ScrollIntoView { kind, id } => tx.scroll_into_view(option_key(kind, &id)),
            Effect::SelectFont { kind, id } => {
                appearance::apply_font_choice(host, kind, &id, tx);
                sync_field_for_kind(host, kind);
            }
            Effect::OverlayOpened => {
                let kind = host.settings_pages().font_picker.open_kind();
                let restore = kind.map(|k| k.key().to_owned());
                host.on_overlay_opened(OVERLAY_ID, restore);
            }
            Effect::OverlayClosed => host.on_overlay_closed(OVERLAY_ID),
        }
    }
}

/// Closes the dropdown without restoring focus (used when leaving Appearance or closing Settings).
pub fn dispose(host: &mut dyn SettingsHost) {
    let Some(kind) = host.settings_pages().font_picker.open_kind() else {
        return;
    };
    let effects = host.settings_pages_mut().font_picker.step(Event::Disposed);
    for eff in effects {
        if eff == Effect::OverlayClosed {
            host.on_overlay_closed(OVERLAY_ID);
        }
    }
    sync_field_for_kind(host, kind);
}

/// Dismisses an open font picker from the overlay stack (restoring focus to the field).
pub fn dismiss(host: &mut dyn SettingsHost, tx: &mut Tx) {
    let Some(kind) = host.settings_pages().font_picker.open_kind() else {
        return;
    };
    dispatch(host, Event::Closed { restore_focus: true }, tx);
    sync_field_for_kind(host, kind);
}

fn open(host: &mut dyn SettingsHost, kind: FontKind, focus_input: bool, tx: &mut Tx) {
    tx.instant();
    if let Some(prev) = host.settings_pages().font_picker.open_kind()
        && prev != kind
    {
        sync_field_for_kind(host, prev);
    }
    let current_id = saved_id(host.settings(), kind).to_owned();
    dispatch(host, Event::Opened { kind, current_id, focus_input }, tx);
}

fn toggle(host: &mut dyn SettingsHost, kind: FontKind, tx: &mut Tx) {
    tx.instant();
    if host.settings_pages().font_picker.is_open_for(kind) {
        dispatch(host, Event::Closed { restore_focus: true }, tx);
        sync_field_for_kind(host, kind);
    } else {
        open(host, kind, true, tx);
    }
}

fn close_with_pending(
    host: &mut dyn SettingsHost,
    kind: FontKind,
    restore_focus: bool,
    blur_field: bool,
    tx: &mut Tx,
) {
    tx.instant();
    let filter_active = host.settings_pages().font_picker.filter_active();
    let typed = field_ref(host.settings_pages(), kind).text.trim().to_owned();
    if filter_active {
        if typed.is_empty() {
            dispatch(host, Event::Committed { kind, id: String::new() }, tx);
        } else if let Some(exact) = find_exact_option(kind, &typed) {
            dispatch(host, Event::Committed { kind, id: exact.to_owned() }, tx);
        } else {
            dispatch(host, Event::Closed { restore_focus }, tx);
            sync_field_for_kind(host, kind);
        }
    } else {
        dispatch(host, Event::Closed { restore_focus }, tx);
    }
    if blur_field {
        field_of(host.settings_pages_mut(), kind).focused = false;
        if !restore_focus {
            tx.blur();
        }
    }
}

fn submit_field(host: &mut dyn SettingsHost, kind: FontKind, tx: &mut Tx) {
    tx.instant();
    if host.settings_pages().font_picker.is_open_for(kind) {
        let options = filtered_options_for_state(host, kind);
        let filter_active = host.settings_pages().font_picker.filter_active();
        let active = resolve_active_id(
            &options,
            host.settings_pages().font_picker.active_id(),
            saved_id(host.settings(), kind),
            filter_active,
        );
        if let Some(id) = active {
            dispatch(host, Event::Committed { kind, id: id.to_owned() }, tx);
            return;
        }
    }
    let typed = field_ref(host.settings_pages(), kind).text.trim().to_owned();
    let target = find_exact_option(kind, &typed).map_or(typed, str::to_owned);
    dispatch(host, Event::Committed { kind, id: target }, tx);
}

/// Handles keyboard navigation while a font picker dropdown is open (`key_band::POPUP`).
pub fn key(host: &mut dyn SettingsHost, ev: &KeyEvent, tx: &mut Tx) -> bool {
    let State::Open { kind, .. } = &host.settings_pages().font_picker else {
        return false;
    };
    let kind = *kind;
    let edit = field_ref(host.settings_pages(), kind);
    if edit.is_composing() {
        return false;
    }
    let no_mod = !(ev.mods.shift || ev.mods.ctrl || ev.mods.alt || ev.mods.cmd);
    let nav = if let Some(step) = popover::nav_step_tx(ev, false, tx) {
        Some(if step > 0 { NavDir::Next } else { NavDir::Prev })
    } else if no_mod {
        match &ev.key {
            Key::PageDown => Some(NavDir::PageDown(PAGE_STEP)),
            Key::PageUp => Some(NavDir::PageUp(PAGE_STEP)),
            Key::Home if edit.text.is_empty() => Some(NavDir::First),
            Key::End if edit.text.is_empty() => Some(NavDir::Last),
            _ => None,
        }
    } else {
        None
    };
    if let Some(direction) = nav {
        let options = filtered_options_for_state(host, kind);
        let filtered_ids: Vec<&'static str> = options.iter().map(|o| o.id).collect();
        tx.instant();
        dispatch(host, Event::KeyboardNav { direction, filtered_ids }, tx);
        return true;
    }
    match &ev.key {
        Key::Enter if no_mod => {
            if tx.key_repeat() {
                return true;
            }
            submit_field(host, kind, tx);
            true
        }
        Key::Escape => {
            if !tx.key_repeat() {
                tx.instant();
                dispatch(host, Event::Closed { restore_focus: true }, tx);
                sync_field_for_kind(host, kind);
            }
            true
        }
        Key::Tab => {
            close_with_pending(host, kind, false, false, tx);
            false
        }
        _ => false,
    }
}

fn on_field_key(host: &mut dyn SettingsHost, kind: FontKind, ev: &KeyEvent, tx: &mut Tx) -> bool {
    if host.settings_pages().font_picker.is_open_for(kind) {
        return false;
    }
    let no_mod = !(ev.mods.shift || ev.mods.ctrl || ev.mods.alt || ev.mods.cmd);
    let alt_down = ev.mods.alt && !ev.mods.ctrl && !ev.mods.cmd && !ev.mods.shift;
    match &ev.key {
        Key::Down if no_mod || alt_down => {
            open(host, kind, true, tx);
            true
        }
        Key::Escape if no_mod => {
            let want = saved_text(host.settings(), kind);
            if field_ref(host.settings_pages(), kind).text != want {
                tx.instant();
                sync_field_for_kind(host, kind);
                true
            } else {
                false
            }
        }
        _ => false,
    }
}

fn on_field_blur(host: &mut dyn SettingsHost, kind: FontKind, tx: &mut Tx) {
    if host.settings_pages().font_picker.is_open_for(kind) {
        close_with_pending(host, kind, false, false, tx);
        return;
    }
    let typed = field_ref(host.settings_pages(), kind).text.trim().to_owned();
    let want = saved_text(host.settings(), kind);
    if typed == want {
        return;
    }
    if typed.is_empty() {
        appearance::apply_font_choice(host, kind, "", tx);
        sync_field_for_kind(host, kind);
    } else if let Some(exact) = find_exact_option(kind, &typed) {
        appearance::apply_font_choice(host, kind, exact, tx);
        sync_field_for_kind(host, kind);
    } else {
        sync_field_for_kind(host, kind);
    }
}

/// Renders one inline font combo input (`TextInput` + trailing dropdown chevron) and mounts its
/// anchored searchable system-font listbox portal when open for `kind`.
pub fn field<H: SettingsHost + 'static>(
    s: &H,
    p: &Pal,
    kind: FontKind,
    style: TextStyle,
) -> El {
    let open_here = s.settings_pages().font_picker.is_open_for(kind);
    let edit = field_ref(s.settings_pages(), kind);
    let label = label_for(kind);
    let placeholder = placeholder_for(kind);

    let active_desc = if open_here {
        let options = filtered_options_for_state(s, kind);
        resolve_active_id(
            &options,
            s.settings_pages().font_picker.active_id(),
            saved_id(s.settings(), kind),
            s.settings_pages().font_picker.filter_active(),
        )
        .map(|id| option_key(kind, id))
    } else {
        None
    };

    let chevron = row()
        .key(kind.toggle_key())
        .role("button")
        .label_static(t!("rune.settings.appearance.font.toggle"))
        .has_popup(HasPopup::Listbox)
        .expanded(open_here)
        .tab_index(-1)
        .size(20.0, 20.0)
        .mr(-4.0)
        .center()
        .radius(4.0)
        .hover(p.hover)
        .press(p.pressed)
        .focus_default(p)
        .preserve_focus_on_press(true)
        .child(opencode_ui::style::turn_icon(
            icon(&ic::CHEVRON_DOWN, 14.0).color(p.icon_muted),
            if open_here { std::f32::consts::PI } else { 0.0 },
        ))
        .on_press(move |s: &mut H, tx: &mut Tx| toggle(s, kind, tx));

    let mut input = TextInput::new(edit)
        .placeholder(placeholder.to_owned())
        .label(label.to_owned())
        .width(if crate::rows_wrap() { None } else { Some(220.0) })
        .text_style(style)
        .height(28.0)
        .spellcheck(false)
        .auto_complete(rune::AutoComplete::List)
        .active_descendant(active_desc)
        .selection_style(p.field_selection)
        .trailing(chevron)
        .on_edit(move |s: &mut H| field_of(s.settings_pages_mut(), kind))
        .on_input_press(move |s: &mut H, _, tx| {
            if !s.settings_pages().font_picker.is_open_for(kind) {
                open(s, kind, false, tx);
            }
            false
        })
        .on_change(move |s: &mut H, tx: &mut Tx| {
            tx.instant();
            dispatch(s, Event::Edited { kind }, tx);
        })
        .on_key(move |s: &mut H, ev, tx| on_field_key(s, kind, ev, tx))
        .on_submit(move |s: &mut H, tx: &mut Tx| submit_field(s, kind, tx))
        .on_blur(move |s: &mut H, tx: &mut Tx| on_field_blur(s, kind, tx))
        .build(&kit(p))
        .key(kind.key());

    if open_here && let Some((scrim, placed)) = popover_portals::<H>(s, p, kind) {
        input = input
            .portal(opencode_ui::portal::POPOVERS, scrim)
            .portal(opencode_ui::portal::POPOVERS, placed);
    }
    input
}

fn popover_portals<H: SettingsHost + 'static>(
    s: &H,
    p: &Pal,
    kind: FontKind,
) -> Option<(El, El)> {
    let State::Open {
        kind: open_kind,
        filter_active,
        active_id,
    } = &s.settings_pages().font_picker
    else {
        return None;
    };
    if *open_kind != kind {
        return None;
    }
    let query = if *filter_active {
        field_ref(s.settings_pages(), kind).text.as_str()
    } else {
        ""
    };
    let options = collect_options(kind, query);
    let saved = saved_id(s.settings(), kind);
    let resolved_active = resolve_active_id(&options, active_id.as_deref(), saved, *filter_active);

    let body = if options.is_empty() {
        row()
            .key("settings-font-picker-empty")
            .role("status")
            .h(36.0)
            .mx(4.0)
            .px(8.0)
            .center_y()
            .child(text(t!("palette.empty")).font(OPTION_TEXT).color(p.faint))
    } else {
        let has_system = options.iter().any(|o| o.group != OptionGroup::BuiltIn);
        let est_h = estimate_list_height(&options, has_system);
        let mut list = popover::List::new(LIST_KEY, popover::MENU);
        if let Some(window) =
            popover::ViewportWindow::read_if_overflow(SCROLL_KEY, LIST_KEY, est_h, POPOVER_MAX_H)
        {
            list = list.windowed(window);
        }
        let total = options.len();
        let mut prev_group: Option<OptionGroup> = None;
        for (idx, opt) in options.iter().enumerate() {
            if has_system && prev_group != Some(opt.group) {
                list.header(p, group_key(opt.group), group_title(kind, opt.group));
                prev_group = Some(opt.group);
            }
            let selected = matches_font_name(opt.id, saved);
            let active = resolved_active == Some(opt.id);
            let mark = if *filter_active { match_range(opt.id, query) } else { None };
            let id = opt.id;
            let is_default = opt.is_default;
            let show_mono_tag = kind == FontKind::Ui && opt.is_mono && !is_default;
            list.option_lazy(active, selected, || {
                let mut o = popover::Opt::new(option_key(kind, id), id)
                    .role("option")
                    .active(active)
                    .checked(selected)
                    .mark(mark);
                if is_default {
                    o = o.after(text(t!("common.default")).font(popover::HINT).color(p.faint));
                } else if show_mono_tag {
                    o = o.after(
                        text(t!("rune.settings.appearance.font.monoTag"))
                            .font(popover::HINT)
                            .color(p.faint),
                    );
                }
                popover::option_tx(
                    p,
                    popover::MENU.for_pointer(),
                    o,
                    move |s: &mut H, tx: &mut Tx| {
                        tx.instant();
                        dispatch(s, Event::PointerMoved { id: id.to_owned() }, tx);
                    },
                    move |s: &mut H, tx: &mut Tx| {
                        tx.instant();
                        dispatch(s, Event::Committed { kind, id: id.to_owned() }, tx);
                    },
                )
                .focus_selected(active)
                .preserve_focus_on_press(true)
                .position_in_set(idx + 1, total)
            });
        }
        list.build(SCROLL_KEY, POPOVER_MAX_H)
    };

    let inner = col()
        .w_full()
        .shrink()
        .min_h(0.0)
        .clip_rounded(8.0)
        .child(body);

    let surface = col()
        .key(POPOVER_KEY)
        .role("listbox")
        .label_static(label_for(kind))
        .w(POPOVER_WIDTH)
        .radius(8.0)
        .fill(p.layer1)
        .elevate(p.floating)
        .transition(Transition::none())
        .motion(rune::Spring::NONE)
        .instant_changes()
        .escape_band(EscapeBand::POPOVER)
        .preserve_focus_on_press(true)
        .on_press(|_: &mut H| {})
        .on_escape(move |s: &mut H, tx: &mut Tx| {
            tx.instant();
            dispatch(s, Event::Closed { restore_focus: true }, tx);
            sync_field_for_kind(s, kind);
        })
        .child(inner);

    let scrim = crate::dismiss_scrim::<H>(SCRIM_KEY, move |s: &mut H, tx: &mut Tx| {
        close_with_pending(s, kind, false, true, tx);
    });
    let placed = surface
        .anchored_fit(kind.key().to_owned(), Side::Bottom, Align::End, 4.0)
        .anchored_round();
    Some((scrim, placed))
}
