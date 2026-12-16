//! Settings › Preferences (`settings/general/general.tsx`): Interface layout, Language, Default
//! environment, Auto-accept permissions, Show agent, Follow-up behavior, Submit question answers
//! with, Pinch to zoom and Spellcheck, this app's own rows (Terminal placement, macOS Option-as-Meta, Windows shell
//! prompt marks), and the sections plugins put on the page (`PluginSettingsSections page="general"`).

use std::borrow::Cow;

use opencode_i18n::{key, t};
use opencode_ui::focus::FocusExt;
use opencode_ui::keymap::Bind;
use opencode_ui::palette::Pal;
use opencode_ui::popup::PopupHost;
use opencode_ui::style::UI;
use rune::{Color, El, Tx, col, row, text};

use super::{header_with, page_with};
use crate::host::SettingsHost;
use crate::preferences::{self, ChoiceCurrent, ChoiceWrite, PreferenceKey, PreferencePage, PreferenceRow, RowDescription, map_options};
use crate::types::{DockPlacement, TabLayout, TerminalMarkShell};
use crate::{Choice as _, FollowUp, Navigation, QuestionSubmitKey, Settings, StartIn, TabGrouping, TitlebarPosition, Worktree, change_settings, list, set_terminal_placement, setting, setting_at, switch};

fn proto_tabs(st: &Settings, _: &dyn SettingsHost) -> bool {
    st.navigation_prototype() && st.navigation() == Navigation::Tabs
}

fn is_macos(_: &Settings, _: &dyn SettingsHost) -> bool {
    cfg!(target_os = "macos")
}

fn current_locale(_: &dyn SettingsHost) -> &str {
    opencode_i18n::locale().id()
}

/// New sessions start in: Default directory names the folder the server reports (`GET /api/location`).
fn start_in_description(st: &Settings, s: &dyn SettingsHost) -> Cow<'static, str> {
    match (st.start_in, s.server_directory()) {
        (StartIn::Directory, Some(dir)) => Cow::Owned(t!("rune.settings.newSession.startIn.directoryDescription", directory = dir)),
        (StartIn::Directory, None) => Cow::Borrowed(t!("rune.settings.newSession.startIn.directoryUnknown")),
        (StartIn::Project, _) => Cow::Borrowed(t!("rune.settings.newSession.startIn.description")),
    }
}

fn worktree_description(st: &Settings, _: &dyn SettingsHost) -> Cow<'static, str> {
    Cow::Borrowed(match st.worktree {
        Worktree::Default => t!("rune.settings.newSession.worktree.defaultDescription"),
        Worktree::New => t!("rune.settings.newSession.worktree.newDescription"),
        Worktree::LastUsed => t!("rune.settings.newSession.worktree.lastUsedDescription"),
    })
}

fn follow_up_description(_: &Settings, _: &dyn SettingsHost) -> Cow<'static, str> {
    let alternate = Bind::SubmitAlternate.chord().map_or_else(String::new, opencode_ui::keymap::base::sentence);
    Cow::Owned(t!("settings.general.row.followUpBehavior.description", keybind = alternate))
}

fn question_submit_description(st: &Settings, _: &dyn SettingsHost) -> Cow<'static, str> {
    let other_enter = key_words(st.question_submit.other());
    Cow::Owned(t!("settings.general.row.questionSubmitKey.description", keybind = other_enter))
}

/// A chord as Desktop's `formatKeybind` writes it in a sentence ("Enter", "Ctrl+Enter").
fn key_words(chord: &str) -> String {
    rune::Keybind::new(chord).chords().first().map_or_else(String::new, |c| opencode_ui::keymap::base::sentence(*c))
}

fn toggle_terminal_mark(s: &mut dyn SettingsHost, id: &'static str) {
    change_settings(s, |x| {
        if x.terminal_marks.iter().any(|m| m == id) {
            x.terminal_marks.retain(|m| m != id);
        } else {
            x.terminal_marks.push(id.to_owned());
        }
    });
}

const fn gen_switch(
    target: &'static str,
    control: &'static str,
    title: opencode_i18n::Key,
    description: opencode_i18n::Key,
    get: fn(&Settings) -> bool,
    write: fn(&mut Settings, bool),
) -> PreferenceRow {
    PreferenceRow::switch(PreferencePage::General, PreferenceKey::new(target, control), title, description, get, write)
}

const fn gen_switch_host(
    target: &'static str,
    control: &'static str,
    title: opencode_i18n::Key,
    description: opencode_i18n::Key,
    get: fn(&Settings) -> bool,
    write: fn(&mut dyn SettingsHost, bool),
) -> PreferenceRow {
    PreferenceRow::switch_host(PreferencePage::General, PreferenceKey::new(target, control), title, description, get, write)
}

const fn gen_choice<C: crate::Choice>(
    target: &'static str,
    control: &'static str,
    title: opencode_i18n::Key,
    description: RowDescription,
    get: fn(&Settings) -> &'static str,
    write: fn(&mut Settings, &str),
) -> PreferenceRow {
    PreferenceRow::choice::<C>(PreferencePage::General, PreferenceKey::new(target, control), title, description, get, write)
}

const fn gen_select(
    target: &'static str,
    control: &'static str,
    title: opencode_i18n::Key,
    description: RowDescription,
    options: fn(&dyn SettingsHost) -> Vec<(String, String)>,
    current: ChoiceCurrent,
    write: ChoiceWrite,
) -> PreferenceRow {
    PreferenceRow::select(PreferencePage::General, PreferenceKey::new(target, control), title, description, options, current, write)
}

/// Legacy Consolidated navigation prototype select rows (`interface-mode.tsx:42-52`).
pub(crate) const PROTO_PREFERENCES: &[PreferenceRow] = &[
    gen_select(
        "settings-tab-position",
        "settings-tab-position",
        key!("settings.general.row.tabPosition.title"),
        RowDescription::None,
        |_| map_options(&[TabLayout::Horizontal, TabLayout::Vertical], TabLayout::name, TabLayout::label),
        ChoiceCurrent::Static(|s| s.tab_position().name()),
        ChoiceWrite::Host(|s, id, tx| s.set_tab_layout(TabLayout::parse(Some(id)), tx)),
    )
    .keywords("top side tabs position vertical horizontal")
    .visible(proto_tabs),
    gen_choice::<TabGrouping>(
        "settings-tab-grouping",
        "settings-tab-grouping",
        key!("settings.general.row.tabGrouping.title"),
        RowDescription::None,
        |s| s.tab_grouping().name(),
        |x, id| x.tab_grouping = TabGrouping::parse(Some(id)),
    )
    .keywords("group tabs project server none")
    .visible(proto_tabs),
];

/// Primary General section switch and choice rows in rendered order.
pub(crate) const MAIN_PREFERENCES: &[PreferenceRow] = &[
    gen_select(
        "settings-language",
        "settings-language-select",
        key!("settings.general.row.language.title"),
        RowDescription::Static(key!("settings.general.row.language.description")),
        |_| opencode_i18n::locales().iter().map(|l| (l.id().to_owned(), l.label().to_owned())).collect(),
        ChoiceCurrent::Borrowed(current_locale),
        ChoiceWrite::Host(|s, id, _| s.set_language(id)),
    )
    .omit_search_description(),
    gen_choice::<StartIn>("settings-new-session-start", "settings-new-session-start-select", key!("rune.settings.newSession.startIn.title"), RowDescription::Dynamic(start_in_description), |s| s.start_in.name(), |x, id| x.start_in = StartIn::parse(Some(id)))
        .search_description(key!("rune.settings.newSession.startIn.description"))
        .keywords("new session start project default directory folder"),
    gen_choice::<Worktree>("settings-new-session-worktree", "settings-new-session-worktree-select", key!("rune.settings.newSession.worktree.title"), RowDescription::Dynamic(worktree_description), |s| s.worktree.name(), |x, id| x.worktree = Worktree::parse(Some(id)))
        .search_description(key!("rune.settings.newSession.worktree.defaultDescription"))
        .keywords("worktree workspace checkout new last used")
        .visible(|st, _| st.start_in == StartIn::Project),
    gen_switch_host("settings-auto-accept-permissions", "auto-accept-switch", key!("command.permissions.autoaccept.enable"), key!("settings.permissions.autoAccept.default.description"), |s| s.auto_accept, |s, on| s.set_auto_accept(on))
        .keywords("permissions approve allow auto accept default"),
    gen_switch("settings-show-custom-agents", "show-agent", key!("settings.general.row.showCustomAgents.title"), key!("settings.general.row.showCustomAgents.description"), |s| s.show_agent, |x, on| x.show_agent = on)
        .omit_search_description(),
    gen_choice::<FollowUp>("settings-follow-up-behavior", "settings-follow-up-behavior-select", key!("settings.general.row.followUpBehavior.title"), RowDescription::Dynamic(follow_up_description), |s| s.follow_up.name(), |x, id| x.follow_up = FollowUp::parse(Some(id)))
        .keywords("queue steer follow up")
        .omit_search_description(),
    // Moved below Follow-up behavior (`packages/app/src/settings/general/general.tsx:327-337`, `opencode#67951`).
    gen_switch("settings-shared-side-panel", "shared-side-panel-switch", key!("settings.general.row.sharedSidePanel.title"), key!("settings.general.row.sharedSidePanel.description"), |s| s.shared_side_panel, |x, on| x.shared_side_panel = on)
        .keywords("right side panel review sidebar persist keep open sessions switch"),
    // `QuestionSubmitKeySetting` (`settings/general/general.tsx:140-168`): only shown for Classic
    // question UI; the New question UI always sends with Enter (`general.tsx:339-341`, `opencode#68047`).
    gen_select(
        "settings-question-submit-key",
        "settings-question-submit-key-select",
        key!("settings.general.row.questionSubmitKey.title"),
        RowDescription::Dynamic(question_submit_description),
        |_| QuestionSubmitKey::ALL.into_iter().map(|k| (k.name().to_owned(), key_words(k.name()))).collect(),
        ChoiceCurrent::Static(|s| s.question_submit.name()),
        ChoiceWrite::Setting(|x, id| x.question_submit = QuestionSubmitKey::parse(Some(id))),
    )
    .keywords("question answer enter shift submit send keyboard newline multiline custom")
    .visible(|st, _| !st.question_composer())
    .omit_search_description(),
    PreferenceRow::switch_host_tx(
        PreferencePage::General,
        PreferenceKey::new("settings-pinch-zoom", "pinch-zoom-switch"),
        key!("settings.general.row.pinchZoom.title"),
        key!("settings.general.row.pinchZoom.description"),
        |s| s.pinch_zoom,
        |s, on, tx| s.set_pinch_zoom(on, tx),
    )
    .omit_search_description(),
    gen_switch("settings-spellcheck", "spellcheck-switch", key!("settings.general.row.spellcheck.title"), key!("settings.general.row.spellcheck.description"), |s| s.spellcheck, |x, on| x.spellcheck = on)
        .keywords("spelling spell check dictionary")
        .omit_search_description(),
    // Official Settings > General (`settings/general/general.tsx:354-361`, opencode#66499).
    #[cfg(not(target_arch = "wasm32"))]
    gen_switch_host("settings-keep-service-running", "keep-service-running-switch", key!("settings.general.row.keepServiceRunning.title"), key!("settings.general.row.keepServiceRunning.description"), |s| s.keep_service_running, |s, on| s.set_keep_service_running(on))
        .keywords("background service server quit exit close stop")
        .omit_search_description(),
    #[cfg(windows)]
    gen_switch(
        "settings-close-to-tray",
        "close-to-tray-switch",
        key!("rune.settings.general.row.closeToTray.title"),
        key!("rune.settings.general.row.closeToTray.description"),
        |s| s.close_to_tray,
        |x, on| x.close_to_tray = on,
    )
    .keywords("close minimize hide tray background taskbar notification area windows")
    .omit_search_description(),
    gen_switch("settings-mobile-diff-wrap", "mobile-diff-wrap-switch", key!("plugin.review.settings.wrapLines.title"), key!("plugin.review.settings.wrapLines.description"), |s| s.mobile_diff_wrap, |x, on| x.mobile_diff_wrap = on)
        .keywords("diff wrap lines")
        .omit_search_description(),
    gen_switch("settings-mobile-titlebar-bottom", "mobile-titlebar-bottom-switch", key!("settings.general.row.mobileTitlebarBottom.title"), key!("settings.general.row.mobileTitlebarBottom.description"), |s| s.mobile_titlebar == TitlebarPosition::Bottom, |x, on| x.mobile_titlebar = if on { TitlebarPosition::Bottom } else { TitlebarPosition::Top })
        .visible(|_, s| s.narrow())
        .unindexed(),
];

/// Platform-specific terminal switch rendered below the segmented `terminal-placement` row.
pub(crate) const TAIL_PREFERENCES: &[PreferenceRow] = &[
    gen_switch("terminal-option-meta", "terminal-option-meta-switch", key!("rune.settings.general.row.terminalOptionMeta.title"), key!("rune.settings.general.row.terminalOptionMeta.description"), |s| s.terminal_option_meta, |x, on| x.terminal_option_meta = on)
        .keywords("terminal option alt meta esc keyboard")
        .visible(is_macos)
        .omit_search_description(),
];

#[inline(never)]
fn interface_mode_row(p: &Pal, control: El) -> (&'static str, El) {
    ("settings-tab-layout", setting_at(p, "settings-tab-layout", t!("settings.general.row.interfaceMode.title"), t!("settings.general.row.interfaceMode.description"), control, false))
}

#[inline(never)]
fn navigation_mode_row(p: &Pal, control: El) -> (&'static str, El) {
    ("settings-navigation", setting_at(p, "settings-navigation", t!("settings.general.row.navigation.title"), t!("settings.general.row.navigation.description"), control, false))
}

#[inline(never)]
fn interface_rows<H: SettingsHost + PopupHost + 'static>(s: &H, p: &Pal) -> Vec<(&'static str, El)> {
    let st = s.settings();
    if st.new_navigation_enabled() {
        return super::sidebar_nav::rows(s, p);
    }
    if !st.navigation_prototype() {
        return vec![interface_mode_row(p, crate::mode_card::interface_control(s, p))];
    }
    let mut rows = vec![navigation_mode_row(p, crate::mode_card::navigation_control(s, p))];
    preferences::push_rows(s, p, PROTO_PREFERENCES, &mut rows);
    rows
}

#[inline(never)]
fn terminal_placement_row(p: &Pal, control: El) -> (&'static str, El) {
    let placement_help = t!("rune.settings.general.row.terminalPlacement.description");
    let placement_help = if cfg!(windows) {
        format!("{placement_help} {}", t!("rune.settings.general.row.terminalPlacement.wslFolder"))
    } else {
        placement_help.to_owned()
    };
    ("terminal-placement", setting(p, "terminal-placement", t!("rune.settings.general.row.terminalPlacement.title"), &placement_help, control))
}

#[inline(never)]
fn terminal_mark_switch_face(p: &Pal, shell: TerminalMarkShell, on: bool) -> El {
    switch(p, &format!("{}-switch", shell.setting_key()), on)
}

#[inline(never)]
fn terminal_mark_row(p: &Pal, shell: TerminalMarkShell, control: El) -> (&'static str, El) {
    let description = match shell {
        TerminalMarkShell::Cmd => t!("rune.settings.general.row.terminalMarks.descriptionCmd").to_owned(),
        TerminalMarkShell::GitBash | TerminalMarkShell::Wsl => t!("rune.settings.general.row.terminalMarks.descriptionBash", shell = shell.label()),
        TerminalMarkShell::Pwsh | TerminalMarkShell::PowerShell => t!("rune.settings.general.row.terminalMarks.description", shell = shell.label()),
    };
    let title = t!("rune.settings.general.row.terminalMarks.title", shell = shell.label());
    (shell.setting_key(), setting(p, shell.setting_key(), &title, &description, control))
}

#[inline(never)]
fn general_section_frame(s: &dyn SettingsHost, p: &Pal, rows: Vec<(&str, El)>) -> El {
    let rows = super::rows(s, p, 20.0, rows);
    super::section(p, "settings-general-section", Some(t!("settings.general.section.general")), list(p, "settings-list", rows))
}

#[inline(never)]
fn build_general_section<H: SettingsHost + PopupHost + 'static>(s: &H, p: &Pal) -> El {
    let mut rows = interface_rows(s, p);
    preferences::push_rows(s, p, MAIN_PREFERENCES, &mut rows);
    rows.push(terminal_placement_row(p, placement(s, p)));
    preferences::push_rows(s, p, TAIL_PREFERENCES, &mut rows);
    if cfg!(windows) {
        let st = s.settings();
        for shell in TerminalMarkShell::ALL {
            let id = shell.id();
            let on = st.terminal_marks.iter().any(|m| m == id);
            let control = terminal_mark_switch_face(p, shell, on).on_press(move |s: &mut H| toggle_terminal_mark(s, id));
            rows.push(terminal_mark_row(p, shell, control));
        }
    }
    general_section_frame(s, p, rows)
}

#[inline(never)]
fn general_page_frame(p: &Pal, general: El, timeline: El, plugins: Vec<El>, help_link: El) -> El {
    let body = col().w_full().gap(32.0).child(general).child(timeline).children(plugins);
    page_with(
        p,
        "settings-general-page",
        header_with(p, t!("settings.tab.preferences"), t!("settings.preferences.description"), Some(help_link)),
        body,
        true,
    )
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
    let visible_servers = s.settings().new_navigation_enabled().then(|| super::sidebar_nav::visible_server_count(s));
    let general_inputs = (
        shared_inputs,
        s.narrow(),
        s.server_directory(),
        opencode_ui::keymap::overrides::version(),
        visible_servers,
    );
    // Isolate native Preferences and Timeline sections from contributed plugin sections so
    // background plugin updates (e.g. `plugin:updater`) rebuild only their own small card.
    let general = rune::region_with("settings-general-section", general_inputs, || build_general_section(s, p));
    let timeline = rune::region_with("settings-timeline-section", shared_inputs, || super::timeline::section(s, p));
    general_page_frame(p, general, timeline, s.plugin_sections_for_page(p, "general"), help_feedback_link::<H>(p))
}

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

/// Official Preferences header link (`general.tsx:335-343`, `external-link.tsx:13`):
/// `ExternalLink` adds `underline` which wins over `no-underline` in Tailwind v4 cascade, so the
/// link rests underlined in `text-muted` and shifts to `text-base` on hover/focus.
#[inline(never)]
fn help_feedback_link<H: SettingsHost + 'static>(p: &Pal) -> El {
    const URL: &str = "https://opencode.ai/desktop-feedback";
    help_feedback_link_face(p).on_press(|s: &mut H, tx: &mut Tx| crate::open_external(s, URL, tx))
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

/// Side or Bottom: where the terminal opens.
#[inline(never)]
fn placement<H: SettingsHost + 'static>(s: &H, p: &Pal) -> El {
    let current = s.settings().terminal_placement;
    let items = [
        (DockPlacement::Side, t!("rune.settings.general.row.terminalPlacement.side")),
        (DockPlacement::Bottom, t!("rune.settings.general.row.terminalPlacement.bottom")),
    ]
    .map(|(pl, label)| {
        placement_radio_face(p, pl, label, current == pl)
            .on_press(move |s: &mut H, tx: &mut Tx| set_terminal_placement(s, pl, tx))
    });
    placement_group_frame(p, items)
}
