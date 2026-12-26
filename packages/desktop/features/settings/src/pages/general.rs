//! Settings › Preferences (`settings/general/general.tsx`): Interface layout, Language, Default
//! environment, Auto-accept permissions, Show agent, Follow-up behavior, Pinch to zoom and
//! Spellcheck, this app's own rows (Terminal placement, macOS Option-as-Meta, Windows shell
//! prompt marks), and the sections plugins put on the page (`PluginSettingsSections page="general"`).

use std::borrow::Cow;

use opencode_i18n::{key, t};
use opencode_ui::focus::FocusExt;
use opencode_ui::keymap::Bind;
use opencode_ui::palette::Pal;
use opencode_ui::popup::PopupHost;
use opencode_ui::style::UI;
use rune::{Color, El, TextEdit, Tx, col, row, text};

use super::{header_with, page_with, text_field_with_commit, BODY};
use crate::host::SettingsHost;
use crate::preferences::{self, ChoiceCurrent, ChoiceWrite, PreferenceKey, PreferencePage, PreferenceRow, RowDescription};
use crate::types::{DockPlacement, TerminalMarkShell};
use crate::{Choice as _, FollowUp, Settings, StartIn, TitlebarPosition, Worktree, change_settings, list, set_terminal_placement, setting, switch};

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
    let strokes = Bind::SubmitAlternate.strokes();
    if strokes.is_empty() {
        return Cow::Borrowed(t!("rune.settings.followUp.unbound"));
    }
    let alternate = opencode_ui::keymap::sequence::sentence(&strokes);
    Cow::Owned(t!("settings.general.row.followUpBehavior.description", keybind = alternate))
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

/// Windows: the shell-windows filter field, as typed (seeded from the saved value when
/// Preferences opens, committed on submit/blur like Appearance's font fields).
#[derive(Default)]
pub struct ShellWindows {
    pub filter: TextEdit,
}

/// Windows: commits the typed hide list. Nothing lands while typing, so the sidecar is never
/// restarted on a half-entered `power`; submit and blur write the trimmed value. Compiled
/// everywhere (the rows above it are gated by a runtime `cfg!(windows)`); the sidecar side
/// ignores it off Windows.
fn commit_shell_window_hide_list(s: &mut dyn SettingsHost, _: &mut Tx) {
    let typed = s.settings_pages().windows_shell_windows.filter.text.trim().to_owned();
    if typed == s.settings().windows_shell_window_hide_list {
        return;
    }
    change_settings(s, |x| x.windows_shell_window_hide_list = typed);
}

fn pick_worktree(host: &mut dyn SettingsHost, id: &str, _: &mut Tx) {
    let picked = Worktree::parse(Some(id));
    if host.settings().worktree == picked { return; }
    change_settings(host, |x| x.worktree = picked);
    host.sync_draft_worktree();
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
    gen_select(
        "settings-new-session-worktree",
        "settings-new-session-worktree-select",
        key!("rune.settings.newSession.worktree.title"),
        RowDescription::Dynamic(worktree_description),
        |_| preferences::map_options(Worktree::ALL, Worktree::name, Worktree::label),
        ChoiceCurrent::Static(|s| s.worktree.name()),
        ChoiceWrite::Host(pick_worktree),
    )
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
    let mut rows = super::sidebar_nav::rows(s, p);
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
        // Windows shell windows (the `OPENCODE_PTY_SHOW_WINDOWS` deployment setting, surfaced):
        // one switch to keep the background shells' child windows off the desktop, and one list
        // of programs to hide beyond the automatic console rule (`all` hides everything).
        let hide = st.windows_hide_shell_windows;
        rows.push((
            "settings-windows-hide-shell-windows",
            setting(
                p,
                "settings-windows-hide-shell-windows",
                t!("rune.settings.general.row.windowsHideShellWindows.title"),
                t!("rune.settings.general.row.windowsHideShellWindows.description"),
                switch(p, "windows-hide-shell-windows-switch", hide)
                    .on_press(move |s: &mut H| change_settings(s, |x| x.windows_hide_shell_windows = !hide)),
            ),
        ));
        rows.push((
            "settings-windows-shell-window-hide-list",
            setting(
                p,
                "settings-windows-shell-window-hide-list",
                t!("rune.settings.general.row.windowsShellWindowHide.title"),
                t!("rune.settings.general.row.windowsShellWindowHide.description"),
                text_field_with_commit::<H>(
                    p,
                    "windows-shell-window-hide-list-field",
                    t!("rune.settings.general.row.windowsShellWindowHide.title"),
                    "cmd, powershell, terminal, or all",
                    &s.settings_pages().windows_shell_windows.filter,
                    BODY,
                    |st: &mut super::State| &mut st.windows_shell_windows.filter,
                    |_, _| {},
                    commit_shell_window_hide_list,
                ),
            ),
        ));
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
    let general_inputs = (
        shared_inputs,
        s.narrow(),
        s.server_directory(),
        opencode_ui::keymap::overrides::version(),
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
