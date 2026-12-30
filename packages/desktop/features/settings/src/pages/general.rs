//! Settings › General: display language, spellcheck, app lifecycle (background service, system
//! tray), and plugin-contributed app sections (`Updates`).

use opencode_i18n::{key, t};
use opencode_ui::focus::FocusExt;
use opencode_ui::palette::Pal;
use opencode_ui::popup::PopupHost;
use rune::{El, Tx, col, row, text};

use super::{header_with, page_with};
use crate::host::SettingsHost;
use crate::list;
use crate::preferences::{self, ChoiceCurrent, ChoiceWrite, PreferenceKey, PreferencePage, PreferenceRow, RowDescription};

const APP: opencode_i18n::Key = key!("rune.settings.general.section.app");

fn current_locale(_: &dyn SettingsHost) -> &str {
    opencode_i18n::locale().id()
}

/// Static preference descriptors hosted on Settings › General.
pub(crate) const PREFERENCES: &[PreferenceRow] = &[
    PreferenceRow::select(
        PreferencePage::General,
        PreferenceKey::new("settings-language", "settings-language-select"),
        key!("settings.general.row.language.title"),
        RowDescription::Static(key!("settings.general.row.language.description")),
        |_| opencode_i18n::locales().iter().map(|l| (l.id().to_owned(), l.label().to_owned())).collect(),
        ChoiceCurrent::Borrowed(current_locale),
        ChoiceWrite::Host(|s, id, _| s.set_language(id)),
    )
    .section(APP)
    .keywords("locale translation")
    .omit_search_description(),
    PreferenceRow::switch(
        PreferencePage::General,
        PreferenceKey::new("settings-spellcheck", "spellcheck-switch"),
        key!("settings.general.row.spellcheck.title"),
        key!("settings.general.row.spellcheck.description"),
        |s| s.spellcheck,
        |x, on| x.spellcheck = on,
    )
    .section(APP)
    .keywords("spelling spell check dictionary typing")
    .omit_search_description(),
    #[cfg(not(target_arch = "wasm32"))]
    PreferenceRow::switch_host(
        PreferencePage::General,
        PreferenceKey::new("settings-keep-service-running", "keep-service-running-switch"),
        key!("settings.general.row.keepServiceRunning.title"),
        key!("settings.general.row.keepServiceRunning.description"),
        |s| s.keep_service_running,
        |s, on| s.set_keep_service_running(on),
    )
    .section(APP)
    .keywords("background service server quit exit close stop")
    .omit_search_description(),
    #[cfg(not(target_arch = "wasm32"))]
    PreferenceRow::switch(
        PreferencePage::General,
        PreferenceKey::new("settings-close-to-tray", "close-to-tray-switch"),
        key!("rune.settings.general.row.closeToTray.title"),
        key!("rune.settings.general.row.closeToTray.description"),
        |s| s.close_to_tray,
        |x, on| x.close_to_tray = on,
    )
    .section(APP)
    .keywords("close minimize hide tray background taskbar notification area windows linux macos")
    .omit_search_description(),
];

#[inline(never)]
fn help_feedback_link_face(p: &Pal) -> El {
    let words = t!("settings.helpFeedback");
    row()
        .key("settings-help-feedback")
        .role("link")
        .label(words)
        .gap(6.0)
        .center_y()
        .radius(4.0)
        .focus_default(p)
        .hover_group_focus()
        .child(
            col()
                .key("help-label")
                .child(text(words).font(super::NAME_REGULAR).color(p.muted).group_color(p.text))
                .child(
                    rune::el()
                        .key("help-underline")
                        .pin(Some(0.0), None, Some(0.0), Some(1.0))
                        .h(1.0)
                        .fill(p.muted)
                        .child(rune::el().pin(Some(0.0), Some(0.0), Some(0.0), Some(0.0)).fill(p.text).group_opacity(0.0, 1.0)),
                ),
        )
        .child(rune::icon(&super::console_link::ARROW_UP_RIGHT, 14.0).color(p.muted).group_color(p.text))
}

fn help_feedback_link<H: SettingsHost + 'static>(p: &Pal) -> El {
    const URL: &str = "https://opencode.ai/desktop-feedback";
    help_feedback_link_face(p).on_press(|s: &mut H, tx: &mut Tx| crate::open_external(s, URL, tx))
}

#[inline(never)]
pub fn view<H: SettingsHost + PopupHost + 'static>(s: &H, p: &Pal) -> El {
    let shared_inputs = (
        super::pal_key(p),
        (crate::rows_wrap(), crate::compact()),
        opencode_i18n::locale().id(),
        opencode_ui::scroller::device_scale().to_bits(),
        (opencode_ui::style::touch_controls(), opencode_ui::style::hover_none(), opencode_ui::style::settled_software()),
    );
    let app = rune::region_with("settings-general-section", shared_inputs, || {
        let rows = preferences::render_rows(s, p, PREFERENCES);
        super::section(
            p,
            "settings-general-section",
            Some(t!("rune.settings.general.section.app")),
            list(p, "settings-list", super::rows(s, p, 20.0, rows)),
        )
    });
    let body = col()
        .w_full()
        .gap(32.0)
        .child(app)
        .children(s.plugin_sections_for_page(p, "general"));
    page_with(
        p,
        "settings-general-page",
        header_with(p, t!("settings.general.section.general"), t!("rune.settings.general.description"), Some(help_feedback_link::<H>(p))),
        body,
        true,
    )
}