//! Settings › Appearance (`settings/appearance/appearance.tsx`): Color scheme, Theme (with Learn
//! more), the UI, Code and Terminal fonts as 220 pt fields in their own faces, Zoom, Reduce
//! motion, Smooth timeline, Text rendering, and Renderer.

use std::rc::Rc;

use opencode_i18n::{key, t};
use opencode_ui::palette::Pal;
use opencode_ui::popup::PopupHost;
use opencode_ui::terminal_font::{
    ResolveMode, TERMINAL_FALLBACK, is_live_resolvable, resolve_custom,
};
use rune::{ColorSpan, El, Family, Link, LinkPaint, TextEdit, TextStyle, Tx, col, el, text};

use super::{BODY, font_suggest, header, page_with, select, select_some};
use crate::host::SettingsHost;
use crate::preferences::{self, ChoiceCurrent, ChoiceWrite, PreferenceKey, PreferencePage, PreferenceRow, RowDescription, map_options};
use crate::types::{
    CODE_FONTS, Font, ReduceMotion, Renderer, RendererOverride, Scheme, ScreenReaderMode, TERMINAL_FONTS, TextRenderer, UI_FONTS, ZOOM_LEVELS, custom_name, font_index, matches_font_name,
};
use crate::{Settings, TitlebarPosition, list, setting, setting_with};

/// Desktop's defaults, shown as each field's placeholder (`sansDefault`, `monoDefault`,
/// `terminalDefault`, `packages/app/src/settings/model.tsx:41-45`, `opencode#64797`).
const UI_DEFAULT: &str = "Inter";
const CODE_DEFAULT: &str = "OpenMono";
const TERMINAL_DEFAULT: &str = "OpenMono";

fn terminal_preview_family(st: &Settings) -> Family {
    let custom = st.terminal_font_name.trim();
    if !custom.is_empty() {
        return Family::Named(
            resolve_custom(custom, ResolveMode::Live).unwrap_or(TERMINAL_FALLBACK),
        );
    }
    match st.terminal_font {
        0 => Family::Named("CommitMono, OpenMono, OpenMono Icons"),
        1 => Family::Named("IBM Plex Mono, OpenMono, OpenMono Icons"),
        2 => Family::SystemMono,
        _ => Family::Named(TERMINAL_FALLBACK),
    }
}

/// Edit synchronization state for the custom terminal font field.
///
/// Intermediate keystrokes that do not match a built-in preset or an installed system family stay
/// in [`Self::Pending`] until the user either completes a live-resolvable name or commits the
/// field (Enter, blur, leaving Appearance, or closing Settings), avoiding per-keystroke leaks,
/// redundant registry probes, settings disk churn, and terminal flicker.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum TerminalFontEdit {
    #[default]
    Synced,
    Pending,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum TerminalFontEvent {
    Changed { live_ready: bool },
    Commit,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum TerminalFontEffect {
    None,
    Apply,
}

fn step_terminal_edit(
    state: &mut TerminalFontEdit,
    event: TerminalFontEvent,
) -> TerminalFontEffect {
    match (*state, event) {
        (_, TerminalFontEvent::Changed { live_ready: true }) => {
            *state = TerminalFontEdit::Synced;
            TerminalFontEffect::Apply
        }
        (_, TerminalFontEvent::Changed { live_ready: false }) => {
            *state = TerminalFontEdit::Pending;
            TerminalFontEffect::None
        }
        (TerminalFontEdit::Pending, TerminalFontEvent::Commit) => {
            *state = TerminalFontEdit::Synced;
            TerminalFontEffect::Apply
        }
        (TerminalFontEdit::Synced, TerminalFontEvent::Commit) => TerminalFontEffect::None,
    }
}

/// The three font fields as typed.
#[derive(Default)]
pub struct Fields {
    pub ui: TextEdit,
    pub code: TextEdit,
    pub terminal: TextEdit,
    /// The installed-font suggestion list (`font_suggest`), open under whichever field is typing.
    pub suggest: font_suggest::State,
    terminal_edit: TerminalFontEdit,
}

impl Fields {
    /// The fields for the saved fonts: empty for a default, its name otherwise.
    pub fn from(s: &Settings) -> Fields {
        let named = |custom: &str, name: &str, default: bool| TextEdit::new(if !custom.is_empty() { custom } else if default { "" } else { name });
        Fields {
            ui: named(&s.ui_font_name, UI_FONTS[s.ui_font.min(UI_FONTS.len() - 1)].name, s.ui_font == 0),
            code: named(&s.code_font_name, CODE_FONTS[s.code_font.min(CODE_FONTS.len() - 1)].name, s.code_font == 0),
            terminal: named(&s.terminal_font_name, TERMINAL_FONTS[s.terminal_font.min(TERMINAL_FONTS.len() - 1)], s.terminal_font == 3),
            suggest: font_suggest::State::Closed,
            terminal_edit: TerminalFontEdit::Synced,
        }
    }

    pub fn blur(&mut self) {
        self.ui.focused = false;
        self.code.focused = false;
        self.terminal.focused = false;
    }
}

/// The bundled face a typed name is: matched without case or spaces.
fn find(names: &[&str], typed: &str) -> Option<usize> {
    names.iter().position(|n| matches_font_name(n, typed))
}

fn resolve_bundled_font(fonts: &[Font], typed: &str) -> (usize, String) {
    (font_index(fonts, Some(typed)), custom_name(fonts, Some(typed)))
}

fn ui_changed(s: &mut dyn SettingsHost, tx: &mut Tx) {
    let (index, custom) = resolve_bundled_font(&UI_FONTS, s.settings_pages().fonts.ui.text.trim());
    s.set_ui_font(index, &custom, tx);
    font_suggest::typed(s, font_suggest::Field::Ui, tx);
}

fn code_changed(s: &mut dyn SettingsHost, tx: &mut Tx) {
    let (index, custom) = resolve_bundled_font(&CODE_FONTS, s.settings_pages().fonts.code.text.trim());
    s.set_code_font(index, &custom, tx);
    font_suggest::typed(s, font_suggest::Field::Code, tx);
}

fn terminal_target(typed: &str) -> (usize, &str) {
    let found = if typed.is_empty() {
        Some(3)
    } else {
        find(&TERMINAL_FONTS, typed)
            .or_else(|| find(&[TERMINAL_DEFAULT, "CommitMono"], typed).map(|i| [3, 0][i]))
    };
    match found {
        Some(i) => (i, ""),
        None => (3, typed),
    }
}

fn terminal_matches_saved(st: &Settings, index: usize, custom: &str) -> bool {
    st.terminal_font == index && st.terminal_font_name == custom
}

fn terminal_changed(s: &mut dyn SettingsHost, tx: &mut Tx) {
    let typed = s.settings_pages().fonts.terminal.text.trim().to_owned();
    let (index, custom) = terminal_target(&typed);
    let live_ready = custom.is_empty() || is_live_resolvable(custom);
    let effect = step_terminal_edit(
        &mut s.settings_pages_mut().fonts.terminal_edit,
        TerminalFontEvent::Changed { live_ready },
    );
    if effect == TerminalFontEffect::Apply && !terminal_matches_saved(s.settings(), index, custom) {
        s.set_terminal_font(index, custom, tx);
    }
    font_suggest::typed(s, font_suggest::Field::Terminal, tx);
}

fn take_pending_terminal_font(s: &mut dyn SettingsHost) -> Option<(usize, String)> {
    let effect = step_terminal_edit(
        &mut s.settings_pages_mut().fonts.terminal_edit,
        TerminalFontEvent::Commit,
    );
    if effect != TerminalFontEffect::Apply {
        return None;
    }
    let typed = s.settings_pages().fonts.terminal.text.trim().to_owned();
    let (index, custom) = terminal_target(&typed);
    (!terminal_matches_saved(s.settings(), index, custom)).then(|| (index, custom.to_owned()))
}

fn terminal_commit(s: &mut dyn SettingsHost, tx: &mut Tx) {
    if let Some((index, custom)) = take_pending_terminal_font(s) {
        s.set_terminal_font(index, &custom, tx);
    }
}

/// Flushes an un-committed custom terminal font edit when leaving Appearance or closing Settings.
pub(crate) fn commit_terminal_font_on_leave(s: &mut dyn SettingsHost) {
    if let Some((index, custom)) = take_pending_terminal_font(s) {
        s.apply_terminal_font(index, &custom);
    }
}

fn pick_zoom(s: &mut dyn SettingsHost, id: &str, tx: &mut Tx) {
    tx.instant();
    s.set_zoom_level(id.parse::<f32>().unwrap_or(100.0) / 100.0);
}

const COLOR_SCHEME: PreferenceRow = PreferenceRow::select(
    PreferencePage::Appearance,
    PreferenceKey::new("settings-color-scheme", "settings-color-scheme-select"),
    key!("settings.general.row.colorScheme.title"),
    RowDescription::Static(key!("settings.general.row.colorScheme.description")),
    |_| map_options(&Scheme::ALL, Scheme::name, Scheme::label),
    ChoiceCurrent::Static(|s| s.scheme.name()),
    ChoiceWrite::Host(|s, id, tx| s.set_scheme(Scheme::parse(id), tx)),
)
.keywords("dark mode light mode system")
.omit_search_description();

const REDUCE_MOTION: PreferenceRow = PreferenceRow::select(
    PreferencePage::Appearance,
    PreferenceKey::new("settings-reduce-motion", "settings-reduce-motion-select"),
    key!("settings.appearance.row.reduceMotion.title"),
    RowDescription::Static(key!("settings.appearance.row.reduceMotion.description")),
    |_| map_options(&ReduceMotion::ALL, ReduceMotion::name, ReduceMotion::label),
    ChoiceCurrent::Static(|s| s.reduce_motion.name()),
    ChoiceWrite::Host(|s, id, _| s.set_reduce_motion(ReduceMotion::parse(Some(id)))),
)
.keywords("animation accessibility")
.omit_search_description();

const SCREEN_READER: PreferenceRow = PreferenceRow::select(
    PreferencePage::Appearance,
    PreferenceKey::new("settings-screen-reader", "settings-screen-reader-select"),
    key!("rune.settings.appearance.row.screenReader.title"),
    RowDescription::Static(key!("rune.settings.appearance.row.screenReader.description")),
    |_| map_options(&ScreenReaderMode::ALL, ScreenReaderMode::name, ScreenReaderMode::label),
    ChoiceCurrent::Static(|s| s.screen_reader.name()),
    ChoiceWrite::Setting(|s, id| s.screen_reader = ScreenReaderMode::parse(Some(id))),
)
.keywords("accessibility assistive nvda jaws voiceover narrator orca talkback speech");

const PINCH_ZOOM: PreferenceRow = PreferenceRow::switch_host_tx(
    PreferencePage::Appearance,
    PreferenceKey::new("settings-pinch-zoom", "pinch-zoom-switch"),
    key!("settings.general.row.pinchZoom.title"),
    key!("settings.general.row.pinchZoom.description"),
    |s| s.pinch_zoom,
    |s, on, tx| s.set_pinch_zoom(on, tx),
)
.omit_search_description();

const SHARED_SIDE_PANEL: PreferenceRow = PreferenceRow::switch(
    PreferencePage::Appearance,
    PreferenceKey::new("settings-shared-side-panel", "shared-side-panel-switch"),
    key!("settings.general.row.sharedSidePanel.title"),
    key!("settings.general.row.sharedSidePanel.description"),
    |s| s.shared_side_panel,
    |x, on| x.shared_side_panel = on,
)
.keywords("right side panel review sidebar persist keep open sessions switch window layout");

const MOBILE_TITLEBAR_BOTTOM: PreferenceRow = PreferenceRow::switch(
    PreferencePage::Appearance,
    PreferenceKey::new("settings-mobile-titlebar-bottom", "mobile-titlebar-bottom-switch"),
    key!("settings.general.row.mobileTitlebarBottom.title"),
    key!("settings.general.row.mobileTitlebarBottom.description"),
    |s| s.mobile_titlebar == TitlebarPosition::Bottom,
    |x, on| x.mobile_titlebar = if on { TitlebarPosition::Bottom } else { TitlebarPosition::Top },
)
.visible(|_, s| s.narrow())
.unindexed();

pub(crate) const PREFERENCES: &[PreferenceRow] = &[
    COLOR_SCHEME,
    SHARED_SIDE_PANEL,
    MOBILE_TITLEBAR_BOTTOM,
    PINCH_ZOOM,
    REDUCE_MOTION,
    SCREEN_READER,
];

/// Terminal Font row, rendered on Settings › Terminal while sharing [`Fields`] commit logic.
pub(crate) fn terminal_font_row<H: SettingsHost + 'static>(s: &H, p: &Pal) -> (&'static str, El) {
    let mut style = TextStyle::new(13.0, 440.0).lh(16.0).tracking(-0.04);
    style.family = terminal_preview_family(s.settings());
    let edit = &s.settings_pages().fonts.terminal;
    let field = font_suggest::field::<H>(
        s,
        p,
        "settings-terminal-font-input",
        t!("settings.general.row.terminalFont.title"),
        TERMINAL_DEFAULT,
        edit,
        style,
        |st| &mut st.fonts.terminal,
        terminal_changed,
        Some(terminal_commit),
        font_suggest::Field::Terminal,
    );
    (
        "settings-terminal-font",
        setting(p, "settings-terminal-font", t!("rune.settings.terminal.row.font"), t!("settings.general.row.terminalFont.description"), field),
    )
}

fn pick_text_renderer(s: &mut dyn SettingsHost, id: &str, _tx: &mut Tx) {
    s.set_text_renderer(TextRenderer::parse(Some(id)));
}

fn pick_renderer(s: &mut dyn SettingsHost, id: &str, _tx: &mut Tx) {
    s.set_renderer(Renderer::parse(Some(id)));
}

#[cfg(not(target_arch = "wasm32"))]
fn restart_to_apply(s: &mut dyn SettingsHost, tx: &mut Tx) {
    s.relaunch(tx);
}

struct FontFieldSpec<'a> {
    key: &'static str,
    label: &'static str,
    placeholder: &'static str,
    edit: &'a TextEdit,
    style: TextStyle,
    field: fn(&mut super::State) -> &mut TextEdit,
    change: fn(&mut dyn SettingsHost, &mut Tx),
    commit: Option<fn(&mut dyn SettingsHost, &mut Tx)>,
    /// Which field this is, for the installed-font suggestion list.
    suggest: font_suggest::Field,
}

struct SelectArgs<'a, O> {
    key: &'a str,
    label: &'a str,
    options: Vec<O>,
    current: &'a str,
    pick: fn(&mut dyn SettingsHost, &str, &mut Tx),
}

trait AppearanceOps {
    fn wire_theme_link(&self, node: El) -> El;
    fn pref_row(&self, p: &Pal, row: &PreferenceRow) -> (&'static str, El);
    fn theme_trigger(&self, p: &Pal, current_id: &str, current_name: &str) -> El;
    fn font_field(&self, p: &Pal, spec: FontFieldSpec<'_>) -> El;
    fn select_row(&self, p: &Pal, args: SelectArgs<'_, (String, String)>) -> El;
    fn select_some_row(&self, p: &Pal, args: SelectArgs<'_, (String, String, bool)>) -> El;
    fn renderer_about_el(&self, p: &Pal) -> El;
    fn nav_mode_rows(&self, p: &Pal) -> Vec<(&'static str, El)>;
}

impl<H: SettingsHost + PopupHost + 'static> AppearanceOps for H {
    fn wire_theme_link(&self, node: El) -> El {
        node.on_link(|s: &mut H, url: &str, tx: &mut Tx| crate::open_external(s, url, tx))
    }

    fn pref_row(&self, p: &Pal, row: &PreferenceRow) -> (&'static str, El) {
        preferences::render_row(self, p, row)
    }

    fn theme_trigger(&self, p: &Pal, current_id: &str, current_name: &str) -> El {
        super::theme_picker::trigger(self, p, current_id, current_name)
    }

    fn font_field(&self, p: &Pal, spec: FontFieldSpec<'_>) -> El {
        font_suggest::field::<H>(
            self,
            p,
            spec.key,
            spec.label,
            spec.placeholder,
            spec.edit,
            spec.style,
            spec.field,
            spec.change,
            spec.commit,
            spec.suggest,
        )
    }

    fn select_row(&self, p: &Pal, args: SelectArgs<'_, (String, String)>) -> El {
        select(self, p, args.key, args.label, args.options, args.current, args.pick)
    }

    fn select_some_row(&self, p: &Pal, args: SelectArgs<'_, (String, String, bool)>) -> El {
        select_some(self, p, args.key, args.label, args.options, args.current, args.pick)
    }

    fn renderer_about_el(&self, p: &Pal) -> El {
        renderer_about(self, p)
    }

    fn nav_mode_rows(&self, p: &Pal) -> Vec<(&'static str, El)> {
        super::sidebar_nav::rows(self, p)
    }
}

pub fn view<H: SettingsHost + PopupHost + 'static>(s: &H, p: &Pal) -> El {
    view_inner(s, s, p)
}

#[inline(never)]
fn view_inner(s: &dyn SettingsHost, ops: &dyn AppearanceOps, p: &Pal) -> El {
    let st = s.settings();
    let f = &s.settings_pages().fonts;
    let themes = opencode_ui::themes::all();
    let desc = t!("settings.general.row.theme.description");
    let more = t!("common.learnMore");
    let theme_text = format!("{desc} {more}");
    let more_start = desc.len() + 1;
    let more_end = more_start + more.len();
    let theme_about = text(theme_text).key("settings-theme-docs").font(BODY).color(p.muted).wrap();
    let theme_about = if let (Ok(start), Ok(end)) = (u32::try_from(more_start), u32::try_from(more_end)) {
        theme_about.color_spans_shared(Rc::from([ColorSpan::new(start, end, p.accent)]))
    } else {
        theme_about
    };
    let theme_about = ops.wire_theme_link(
        theme_about.link(Link::new(more_start..more_end, "https://opencode.ai/docs/themes").role("link").label(more).hover(LinkPaint::new().color(p.accent_hover))),
    );
    let current_zoom = s.zoom_level();
    let zoom_pct = st.zoom_percent(current_zoom);
    let mut levels: Vec<(String, String)> = ZOOM_LEVELS
        .iter()
        .map(|l| (format!("{}", (l * 100.0).round() as i32), opencode_i18n::percent(f64::from(*l))))
        .collect();
    if !levels.iter().any(|(id, _)| *id == zoom_pct) {
        // Round in f32 like `zoom_percent` and `save_zoom` so halfway values (e.g. 1.1 * 1.05)
        // never pair a "116" option id with a "115%" label.
        let rounded = f64::from((current_zoom * 100.0).round()) / 100.0;
        levels.push((zoom_pct.clone(), opencode_i18n::percent(rounded)));
        levels.sort_by_key(|(id, _)| id.parse::<i32>().unwrap_or(0));
    }
    let (current_theme, current_theme_name) = themes
        .get(opencode_ui::themes::index(&st.theme))
        .map_or((opencode_ui::themes::DEFAULT, "OpenCode"), |t| (t.id.as_str(), t.name.as_str()));
    let face = |family: Family| {
        let mut t = TextStyle::new(13.0, 440.0).lh(16.0).tracking(-0.04);
        t.family = family;
        t
    };
    let theme_rows = vec![
        ops.pref_row(p, &COLOR_SCHEME),
        (
            "settings-theme",
            setting_with(
                p,
                "settings-theme",
                t!("settings.general.row.theme.title"),
                theme_about,
                ops.theme_trigger(p, current_theme, current_theme_name),
                true,
            ),
        ),
        (
            "settings-ui-font",
            setting(
                p,
                "settings-ui-font",
                t!("settings.general.row.uiFont.title"),
                t!("settings.general.row.uiFont.description"),
                ops.font_field(p, FontFieldSpec {
                    key: "settings-ui-font-input",
                    label: t!("settings.general.row.uiFont.title"),
                    placeholder: UI_DEFAULT,
                    edit: &f.ui,
                    style: face(Family::Sans),
                    field: |st| &mut st.fonts.ui,
                    change: ui_changed,
                    commit: None,
                    suggest: font_suggest::Field::Ui,
                }),
            ),
        ),
        (
            "settings-code-font",
            setting(
                p,
                "settings-code-font",
                t!("settings.general.row.font.title"),
                t!("settings.general.row.font.description"),
                ops.font_field(p, FontFieldSpec {
                    key: "settings-code-font-input",
                    label: t!("settings.general.row.font.title"),
                    placeholder: CODE_DEFAULT,
                    edit: &f.code,
                    style: face(Family::Mono),
                    field: |st| &mut st.fonts.code,
                    change: code_changed,
                    commit: None,
                    suggest: font_suggest::Field::Code,
                }),
            ),
        ),
    ];
    let mut window_rows = ops.nav_mode_rows(p);
    window_rows.push(ops.pref_row(p, &SHARED_SIDE_PANEL));
    if MOBILE_TITLEBAR_BOTTOM.is_visible(s) {
        window_rows.push(ops.pref_row(p, &MOBILE_TITLEBAR_BOTTOM));
    }
    window_rows.extend([
        (
            "settings-zoom",
            setting(
                p,
                "settings-zoom",
                t!("settings.appearance.row.zoom.title"),
                t!("settings.appearance.row.zoom.description"),
                ops.select_row(p, SelectArgs {
                    key: "settings-zoom-select",
                    label: t!("settings.appearance.row.zoom.title"),
                    options: levels,
                    current: &zoom_pct,
                    pick: pick_zoom,
                }),
            ),
        ),
        ops.pref_row(p, &PINCH_ZOOM),
    ]);
    let a11y_rows = vec![
        ops.pref_row(p, &REDUCE_MOTION),
        ops.pref_row(p, &SCREEN_READER),
    ];
    let render_rows = vec![
        (
            "settings-text-renderer",
            setting(
                p,
                "settings-text-renderer",
                t!("rune.textRendering.title"),
                &text_rendering_note(s),
                ops.select_some_row(p, SelectArgs {
                    key: "settings-text-renderer-select",
                    label: t!("rune.textRendering.title"),
                    options: {
                        let hardware_gpu = s.hardware_gpu();
                        TextRenderer::ALL
                            .iter()
                            .map(|r| match r.support(hardware_gpu) {
                                rune::SmoothingSupport::No(reason) => (r.name().to_owned(), format!("{} \u{2014} {reason}", r.label()), false),
                                _ => (r.name().to_owned(), r.label().to_owned(), true),
                            })
                            .collect()
                    },
                    current: st.text_renderer.name(),
                    pick: pick_text_renderer,
                }),
            ),
        ),
        (
            "settings-renderer",
            setting_with(
                p,
                "settings-renderer",
                t!("rune.renderer.title"),
                ops.renderer_about_el(p),
                ops.select_row(p, SelectArgs {
                    key: "settings-renderer-select",
                    label: t!("rune.renderer.title"),
                    options: Renderer::ALL.iter().map(|r| (r.name().to_owned(), r.label().to_owned())).collect(),
                    current: st.renderer.name(),
                    pick: pick_renderer,
                }),
                false,
            ),
        ),
    ];
    let body = col()
        .w_full()
        .gap(32.0)
        .child(super::section(p, "settings-appearance-theme", Some(t!("rune.settings.appearance.section.theme")), list(p, "appearance-list", super::rows(s, p, 20.0, theme_rows))))
        .child(super::section(p, "settings-appearance-window", Some(t!("rune.settings.appearance.section.window")), list(p, "appearance-window-list", super::rows(s, p, 20.0, window_rows))))
        .child(super::section(p, "settings-appearance-a11y", Some(t!("rune.settings.appearance.section.accessibility")), list(p, "appearance-a11y-list", super::rows(s, p, 20.0, a11y_rows))))
        .child(super::section(p, "settings-appearance-rendering", Some(t!("rune.settings.appearance.section.rendering")), list(p, "appearance-rendering-list", super::rows(s, p, 20.0, render_rows))));
    page_with(p, "settings-appearance-page", header(p, t!("settings.general.section.appearance"), t!("settings.appearance.description")), body, true)
}

/// Text rendering's description, and what the choice falls back to here when it does.
fn text_rendering_note(s: &dyn SettingsHost) -> String {
    match s.text_rendering_fallback_reason() {
        Some(reason) if !reason.is_empty() => format!("{} {reason}.", t!("rune.textRendering.description")),
        _ => t!("rune.textRendering.description").to_owned(),
    }
}

/// Renderer's description, live GPU/CPU status, optional override note, and inline `Restart to apply`
/// button stacked below the status line so the right-hand select never shifts horizontally.
fn renderer_about<H: SettingsHost + 'static>(s: &H, p: &Pal) -> El {
    let desc = if cfg!(target_arch = "wasm32") {
        t!("rune.renderer.description.web")
    } else {
        t!("rune.renderer.description")
    };
    let effective_launch = s.renderer_override().map_or_else(|| s.launch_renderer(), RendererOverride::renderer);
    let active = if s.active_renderer().is_cpu() {
        t!("rune.renderer.active.cpu")
    } else if effective_launch == Renderer::Cpu {
        t!("rune.renderer.active.gpuForEffect")
    } else {
        t!("rune.renderer.active.gpu")
    };
    let status = match s.renderer_override() {
        Some(RendererOverride::Env(mode)) => format!("{active} {}", t!("rune.renderer.override.env", mode = mode.label())),
        Some(RendererOverride::Flag(mode)) => format!("{active} {}", t!("rune.renderer.override.flag", mode = mode.label())),
        None => active.to_owned(),
    };
    let mut block = col()
        .gap(6.0)
        .child(text(desc).font(BODY).color(p.muted).wrap())
        .child(text(status).key("setting-settings-renderer-status").font(BODY).color(p.muted).wrap());
    if let Some(restart) = renderer_restart_button::<H>(s, p) {
        block = block.child(el().pt(2.0).self_start().child(restart));
    }
    block
}

/// Inline `Restart to apply` button shown beneath the status line on desktop when the chosen
/// renderer differs from the launch mode and no external CLI/env override is active.
#[cfg(not(target_arch = "wasm32"))]
fn renderer_restart_button<H: SettingsHost + 'static>(s: &H, p: &Pal) -> Option<El> {
    if s.renderer_override().is_some() || s.settings().renderer == s.launch_renderer() {
        return None;
    }
    Some(
        opencode_ui::widgets::button(t!("rune.renderer.restart"), rune_kit::ButtonVariant::Neutral)
            .on_press(|s: &mut H, tx: &mut Tx| restart_to_apply(s, tx))
            .build(&opencode_ui::palette::kit(p))
            .key("settings-renderer-restart"),
    )
}

#[cfg(target_arch = "wasm32")]
fn renderer_restart_button<H: SettingsHost + 'static>(_s: &H, _p: &Pal) -> Option<El> {
    None
}
