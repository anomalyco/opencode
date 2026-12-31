//! Settings › Terminal: unifies shell, placement, font, Windows shell integration, leader key,
//! and macOS Option-as-Meta in one clean card.

use opencode_i18n::{key, t};
use opencode_ui::focus::FocusExt;
use opencode_ui::palette::Pal;
use opencode_ui::popup::PopupHost;
#[cfg(windows)]
use opencode_ui::popup::{self, Align, Item, Menu, MenuButton as _};
use opencode_ui::style::UI;
use rune::{Color, El, Tx, row, text};
#[cfg(windows)]
use rune_kit::Select;

use super::{header, page};
use crate::host::SettingsHost;
use crate::preferences::{self, PreferenceKey, PreferencePage, PreferenceRow};
use crate::types::DockPlacement;
#[cfg(windows)]
use crate::types::TerminalMarkShell;
use crate::{Settings, list, set_terminal_placement, setting};

fn is_macos(_: &Settings, _: &dyn SettingsHost) -> bool {
    cfg!(target_os = "macos")
}

/// Static preference descriptors hosted on Settings › Terminal.
pub(crate) const PREFERENCES: &[PreferenceRow] = &[
    PreferenceRow::switch(
        PreferencePage::Terminal,
        PreferenceKey::new("terminal-option-meta", "terminal-option-meta-switch"),
        key!("rune.settings.general.row.terminalOptionMeta.title"),
        key!("rune.settings.general.row.terminalOptionMeta.description"),
        |s| s.terminal_option_meta,
        |x, on| x.terminal_option_meta = on,
    )
    .keywords("terminal option alt meta esc keyboard")
    .visible(is_macos)
    .omit_search_description(),
];

#[cfg(windows)]
const MARKS_KEY: &str = "terminal-marks-select";
#[cfg(windows)]
const MARKS_ANCHOR: &str = "terminal-marks-select-trigger";

#[cfg(windows)]
fn toggle_terminal_mark(s: &mut dyn SettingsHost, id: &str) {
    if !TerminalMarkShell::ALL.iter().any(|sh| sh.id() == id) {
        return;
    }
    crate::change_settings(s, |x| {
        if x.terminal_marks.iter().any(|m| m == id) {
            x.terminal_marks.retain(|m| m != id);
        } else {
            x.terminal_marks.push(id.to_owned());
        }
    });
}

#[cfg(windows)]
fn shell_marks_menu(s: &dyn SettingsHost) -> Menu {
    let marks = &s.settings().terminal_marks;
    let items = TerminalMarkShell::ALL.iter().map(|shell| {
        let on = marks.iter().any(|m| m == shell.id());
        Item::new(shell.id(), shell.label()).checked(on).keep_open()
    });
    Menu::new(t!("rune.settings.terminal.shellIntegration.title"))
        .align(Align::End)
        .min_width(220.0)
        .items(items)
}

#[cfg(windows)]
fn shell_marks_summary(st: &Settings) -> String {
    let enabled: Vec<&str> = TerminalMarkShell::ALL
        .iter()
        .filter(|sh| st.terminal_marks.iter().any(|m| m == sh.id()))
        .map(|sh| sh.label())
        .collect();
    match enabled.as_slice() {
        [] => t!("rune.settings.terminal.shellIntegration.off").to_owned(),
        [only] => (*only).to_owned(),
        many => t!(
            "rune.settings.terminal.shellIntegration.count",
            count = many.len(),
            total = TerminalMarkShell::ALL.len()
        ),
    }
}

#[cfg(windows)]
fn shell_integration_row<H: SettingsHost + PopupHost + 'static>(s: &H, p: &Pal) -> (&'static str, El) {
    let title = t!("rune.settings.terminal.shellIntegration.title");
    let shown = shell_marks_summary(s.settings());
    let open = s.popup().open_at(MARKS_ANCHOR);
    let trigger = Select::new(MARKS_KEY.to_owned(), &[shown.as_str()])
        .current(Some(shown.as_str()))
        .label(title.to_owned())
        .open(open)
        .trigger(&opencode_ui::palette::kit(p))
        .menu_button(MARKS_ANCHOR, |s: &mut H, tx: &mut Tx| {
            tx.instant();
            popup::open_drawn_live(
                s,
                |s: &H| shell_marks_menu(s),
                MARKS_ANCHOR,
                tx,
                |s: &mut H, id, tx| {
                    tx.instant();
                    toggle_terminal_mark(s, id);
                },
                |s: &mut H, picked, tx| {
                    if let Some(id) = picked {
                        tx.instant();
                        toggle_terminal_mark(s, id);
                    }
                },
            );
        });
    (
        "terminal-marks",
        setting(
            p,
            "terminal-marks",
            title,
            t!("rune.settings.terminal.shellIntegration.description"),
            trigger,
        ),
    )
}

#[inline(never)]
fn placement_group_frame(p: &Pal, items: [El; 2]) -> El {
    row()
        .key("terminal-placement-control")
        .role("radiogroup")
        .labelled_by("title")
        .focus_group()
        .gap(2.0)
        .padding(2.0)
        .radius(6.0)
        .fill(p.layer2)
        .children(items)
}

#[inline(never)]
fn placement_radio_face(p: &Pal, pl: DockPlacement, label: &'static str, on: bool) -> El {
    row()
        .key(format!("placement-{}", pl.name()))
        .role("radio")
        .focus_selected(on)
        .focus_default(p)
        .h(24.0)
        .px(10.0)
        .center()
        .radius(4.0)
        .fill(if on { p.bg_base } else { Color::TRANSPARENT })
        .hover(if on { p.bg_base } else { p.hover })
        .child(text(label).font(UI).color(if on { p.text } else { p.muted }))
}

fn placement_row<H: SettingsHost + 'static>(s: &H, p: &Pal) -> (&'static str, El) {
    let current = s.settings().terminal_placement;
    let items = [
        (DockPlacement::Side, t!("rune.settings.general.row.terminalPlacement.side")),
        (DockPlacement::Bottom, t!("rune.settings.general.row.terminalPlacement.bottom")),
    ]
    .map(|(pl, label)| {
        placement_radio_face(p, pl, label, current == pl)
            .on_press(move |s: &mut H, tx: &mut Tx| set_terminal_placement(s, pl, tx))
    });
    let help = t!("rune.settings.general.row.terminalPlacement.description");
    let help = if cfg!(windows) {
        format!("{help} {}", t!("rune.settings.general.row.terminalPlacement.wslFolder"))
    } else {
        help.to_owned()
    };
    (
        "terminal-placement",
        setting(p, "terminal-placement", t!("rune.settings.terminal.row.placement"), &help, placement_group_frame(p, items)),
    )
}

pub fn view<H: SettingsHost + PopupHost + 'static>(s: &H, p: &Pal) -> El {
    let mut rows: Vec<(&str, El)> = Vec::with_capacity(6);
    if let Some(shell) = super::servers::selected_shell_row(s, p) {
        rows.push(shell);
    }
    rows.push(placement_row(s, p));
    rows.push(super::appearance::terminal_font_row(s, p));
    #[cfg(windows)]
    rows.push(shell_integration_row(s, p));
    if let Some(leader) = super::shortcuts::terminal_leader_row(s, p) {
        rows.push(("terminal-leader-key", leader));
    }
    preferences::push_rows(s, p, PREFERENCES, &mut rows);

    let card = list(p, "settings-terminal-list", super::rows(s, p, 20.0, rows));
    page(
        p,
        "settings-terminal-page",
        header(p, t!("rune.settings.tab.terminal"), t!("rune.settings.terminal.description")),
        card,
    )
}