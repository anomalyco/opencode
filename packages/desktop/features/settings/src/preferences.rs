//! Static, single-source preference row descriptors shared by Settings page rendering and
//! Settings search indexing (`search::index`).
//!
//! All descriptors are ordinary `const` values (no proc-macros, no implicit registration, zero
//! per-frame descriptor allocations). Serialization codecs, unknown-field preservation,
//! `Option<bool>` override absence, and legacy profile migrations remain handwritten in `lib.rs`,
//! `prefs.rs`, and `stored.rs`.

use std::borrow::Cow;

use opencode_ui::palette::Pal;
use opencode_ui::popup::PopupHost;
use rune::{El, Tx};

use crate::Settings;
use crate::host::SettingsHost;
use crate::pages::{self, Page};
use crate::prefs::Choice;

/// Built-in Settings page hosting a static [`PreferenceRow`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum PreferencePage {
    General,
    Appearance,
    Network,
    Notifications,
    Experimental,
}

impl PreferencePage {
    /// Converts to the full routed [`Page`].
    pub const fn to_page(self) -> Page {
        match self {
            Self::General => Page::General,
            Self::Appearance => Page::Appearance,
            Self::Network => Page::Network,
            Self::Notifications => Page::Notifications,
            Self::Experimental => Page::Experimental,
        }
    }
}

/// Stable identity for a static Settings preference row.
///
/// `target` is the existing row anchor (`setting-<target>`) and search target
/// (`<page>:<target>`), preserved verbatim across releases and saved profiles.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct PreferenceKey {
    /// Stable row target and search anchor ID (e.g. `"settings-tab-groups"`).
    pub target: &'static str,
    /// Stable Rune element key for the row's switch or select control (e.g. `"tab-groups-switch"`).
    pub control: &'static str,
}

impl PreferenceKey {
    pub const fn new(target: &'static str, control: &'static str) -> Self {
        Self { target, control }
    }
}

/// Description rendered beneath a preference row's title.
#[derive(Clone, Copy)]
pub enum RowDescription {
    /// No description rendered below the row title.
    None,
    /// Static translated message key.
    Static(opencode_i18n::Key),
    /// Dynamic description derived from live settings/host state (e.g. keybind chord or directory).
    Dynamic(fn(&Settings, &dyn SettingsHost) -> Cow<'static, str>),
}

/// How a preference row's description enters Settings search (`search::index`).
#[derive(Clone, Copy)]
pub enum SearchDescription {
    /// Reuse `RowDescription::Static` (or omit when `None`/`Dynamic`).
    SameAsRow,
    /// Omit description from `Entry.description` (matches official `search-catalog.ts` entries).
    Omit,
    /// Index a specific static key (for rows whose rendered description is dynamic).
    Key(opencode_i18n::Key),
}

/// Search-index metadata shared with `search::index`.
#[derive(Clone, Copy)]
pub struct PreferenceSearch {
    pub description: SearchDescription,
    /// Space-separated search synonyms/keywords.
    pub keywords: &'static str,
}

/// Typed mutation path for a boolean switch preference.
#[derive(Clone, Copy)]
pub enum SwitchWrite {
    /// Plain settings update routed through [`crate::change_settings`].
    Setting(fn(&mut Settings, bool)),
    /// Host-mediated update (e.g. `set_auto_accept`, `set_keep_service_running`).
    Host(fn(&mut dyn SettingsHost, bool)),
    /// Host-mediated update requiring [`Tx`] (e.g. `set_pinch_zoom`, one-time navigation seeding).
    HostTx(fn(&mut dyn SettingsHost, bool, &mut Tx)),
}

/// Boolean switch control descriptor.
#[derive(Clone, Copy)]
pub struct SwitchControl {
    pub get: fn(&Settings) -> bool,
    /// Optional host-dependent effective reader (e.g. settled-software default for `smoothTimelineV2`).
    pub get_host: Option<fn(&dyn SettingsHost) -> bool>,
    pub set: SwitchWrite,
    /// Also attach `.label_static(title)` in addition to `labelled_by("title")`.
    pub label_static: bool,
}

impl SwitchControl {
    /// Reads the switch's current effective value for `host`.
    pub fn current(&self, host: &dyn SettingsHost) -> bool {
        match self.get_host {
            Some(get) => get(host),
            None => (self.get)(host.settings()),
        }
    }
}

/// Reads a choice preference's active option ID without allocating.
#[derive(Clone, Copy)]
pub enum ChoiceCurrent {
    /// Static variant name read directly from [`Settings`].
    Static(fn(&Settings) -> &'static str),
    /// Host-dependent option ID borrowed from `host` or static tables.
    Borrowed(fn(&dyn SettingsHost) -> &str),
}

/// Typed mutation path for a single-select choice preference.
#[derive(Clone, Copy)]
pub enum ChoiceWrite {
    /// Plain settings update routed through [`crate::change_settings`].
    Setting(fn(&mut Settings, &str)),
    /// Host-mediated update (for side effects like `sync_tab_layout`, `play_sound`, or host setters).
    Host(fn(&mut dyn SettingsHost, &str, &mut Tx)),
}

impl ChoiceWrite {
    /// Applies option `id`, routing plain updates through [`crate::change_settings`].
    pub fn apply(self, host: &mut dyn SettingsHost, id: &str, tx: &mut Tx) {
        match self {
            Self::Setting(write) => crate::change_settings(host, |x| write(x, id)),
            Self::Host(write) => write(host, id, tx),
        }
    }
}

/// Single-select choice control descriptor.
#[derive(Clone, Copy)]
pub struct ChoiceControl {
    pub options: fn(&dyn SettingsHost) -> Vec<(String, String)>,
    pub current: ChoiceCurrent,
    pub set: ChoiceWrite,
    /// Optional highlight callback while navigating the open dropdown (e.g. sound preview).
    pub preview: Option<fn(&mut dyn SettingsHost, &str)>,
}

impl ChoiceControl {
    /// Reads the currently selected option ID without allocating.
    pub fn current<'a>(&self, host: &'a dyn SettingsHost) -> &'a str {
        match self.current {
            ChoiceCurrent::Static(get) => get(host.settings()),
            ChoiceCurrent::Borrowed(get) => get(host),
        }
    }

}

/// Typed UI control attached to a [`PreferenceRow`].
#[derive(Clone, Copy)]
pub enum PreferenceControl {
    Switch(SwitchControl),
    Choice(ChoiceControl),
}

/// Single-source static metadata for a Settings switch or choice row.
#[derive(Clone, Copy)]
pub struct PreferenceRow {
    pub page: PreferencePage,
    pub section: Option<opencode_i18n::Key>,
    pub key: PreferenceKey,
    pub title: opencode_i18n::Key,
    pub description: RowDescription,
    pub visible: fn(&Settings, &dyn SettingsHost) -> bool,
    pub search: Option<PreferenceSearch>,
    pub control: PreferenceControl,
}

fn always_visible(_: &Settings, _: &dyn SettingsHost) -> bool {
    true
}

fn choice_options<C: Choice>(_: &dyn SettingsHost) -> Vec<(String, String)> {
    C::ALL.iter().map(|c| (c.name().to_owned(), c.label().to_owned())).collect()
}

/// Maps a slice of copyable enum variants to `(name, label)` picker pairs.
pub(crate) fn map_options<T: Copy>(items: &[T], name: fn(T) -> &'static str, label: fn(T) -> &'static str) -> Vec<(String, String)> {
    items.iter().copied().map(|v| (name(v).to_owned(), label(v).to_owned())).collect()
}

impl PreferenceRow {
    const fn new(page: PreferencePage, key: PreferenceKey, title: opencode_i18n::Key, description: RowDescription, control: PreferenceControl) -> Self {
        Self {
            page,
            section: None,
            key,
            title,
            description,
            visible: always_visible,
            search: Some(PreferenceSearch { description: SearchDescription::SameAsRow, keywords: "" }),
            control,
        }
    }

    /// Plain boolean switch routed through [`crate::change_settings`].
    pub const fn switch(
        page: PreferencePage,
        key: PreferenceKey,
        title: opencode_i18n::Key,
        description: opencode_i18n::Key,
        get: fn(&Settings) -> bool,
        write: fn(&mut Settings, bool),
    ) -> Self {
        Self::new(
            page,
            key,
            title,
            RowDescription::Static(description),
            PreferenceControl::Switch(SwitchControl { get, get_host: None, set: SwitchWrite::Setting(write), label_static: false }),
        )
    }

    /// Host-mediated boolean switch (no [`Tx`]).
    pub const fn switch_host(
        page: PreferencePage,
        key: PreferenceKey,
        title: opencode_i18n::Key,
        description: opencode_i18n::Key,
        get: fn(&Settings) -> bool,
        write: fn(&mut dyn SettingsHost, bool),
    ) -> Self {
        Self::new(
            page,
            key,
            title,
            RowDescription::Static(description),
            PreferenceControl::Switch(SwitchControl { get, get_host: None, set: SwitchWrite::Host(write), label_static: false }),
        )
    }

    /// Host-mediated boolean switch requiring [`Tx`] (for layout sync or migrations).
    pub const fn switch_host_tx(
        page: PreferencePage,
        key: PreferenceKey,
        title: opencode_i18n::Key,
        description: opencode_i18n::Key,
        get: fn(&Settings) -> bool,
        write: fn(&mut dyn SettingsHost, bool, &mut Tx),
    ) -> Self {
        Self::new(
            page,
            key,
            title,
            RowDescription::Static(description),
            PreferenceControl::Switch(SwitchControl { get, get_host: None, set: SwitchWrite::HostTx(write), label_static: false }),
        )
    }

    /// Closed [`Choice`] select routed through [`crate::change_settings`].
    pub const fn choice<C: Choice>(
        page: PreferencePage,
        key: PreferenceKey,
        title: opencode_i18n::Key,
        description: RowDescription,
        current: fn(&Settings) -> &'static str,
        write: fn(&mut Settings, &str),
    ) -> Self {
        Self::select(page, key, title, description, choice_options::<C>, ChoiceCurrent::Static(current), ChoiceWrite::Setting(write))
    }

    /// General single-select row (for inherent enums, dynamic option lists, or host callbacks).
    pub const fn select(
        page: PreferencePage,
        key: PreferenceKey,
        title: opencode_i18n::Key,
        description: RowDescription,
        options: fn(&dyn SettingsHost) -> Vec<(String, String)>,
        current: ChoiceCurrent,
        set: ChoiceWrite,
    ) -> Self {
        Self::new(page, key, title, description, PreferenceControl::Choice(ChoiceControl { options, current, set, preview: None }))
    }

    pub const fn section(mut self, section: opencode_i18n::Key) -> Self {
        self.section = Some(section);
        self
    }

    pub const fn keywords(mut self, keywords: &'static str) -> Self {
        if let Some(mut search) = self.search {
            search.keywords = keywords;
            self.search = Some(search);
        }
        self
    }

    pub const fn visible(mut self, predicate: fn(&Settings, &dyn SettingsHost) -> bool) -> Self {
        self.visible = predicate;
        self
    }

    pub const fn omit_search_description(mut self) -> Self {
        if let Some(mut search) = self.search {
            search.description = SearchDescription::Omit;
            self.search = Some(search);
        }
        self
    }

    pub const fn search_description(mut self, key: opencode_i18n::Key) -> Self {
        if let Some(mut search) = self.search {
            search.description = SearchDescription::Key(key);
            self.search = Some(search);
        }
        self
    }

    pub const fn unindexed(mut self) -> Self {
        self.search = None;
        self
    }

    pub const fn label_static(mut self) -> Self {
        if let PreferenceControl::Switch(mut sw) = self.control {
            sw.label_static = true;
            self.control = PreferenceControl::Switch(sw);
        }
        self
    }

    pub const fn read_host(mut self, get: fn(&dyn SettingsHost) -> bool) -> Self {
        if let PreferenceControl::Switch(mut sw) = self.control {
            sw.get_host = Some(get);
            self.control = PreferenceControl::Switch(sw);
        }
        self
    }

    pub const fn preview(mut self, highlight: fn(&mut dyn SettingsHost, &str)) -> Self {
        if let PreferenceControl::Choice(mut ch) = self.control {
            ch.preview = Some(highlight);
            self.control = PreferenceControl::Choice(ch);
        }
        self
    }

    /// Whether this row is currently visible in both page rendering and Settings search.
    pub fn is_visible(&self, host: &dyn SettingsHost) -> bool {
        (self.visible)(host.settings(), host)
    }

    /// Translated title string in the active locale.
    pub fn title_text(&self) -> &'static str {
        opencode_i18n::I18N.text(self.title)
    }

    /// Translated description string for rendering (borrowed when static or empty).
    pub fn description_text(&self, host: &dyn SettingsHost) -> Cow<'static, str> {
        match self.description {
            RowDescription::None => Cow::Borrowed(""),
            RowDescription::Static(key) => Cow::Borrowed(opencode_i18n::I18N.text(key)),
            RowDescription::Dynamic(format) => format(host.settings(), host),
        }
    }

    /// Translation key indexed as `search::Entry.description`, if any.
    pub fn search_description_key(&self) -> Option<opencode_i18n::Key> {
        let search = self.search?;
        match search.description {
            SearchDescription::SameAsRow => match self.description {
                RowDescription::Static(key) => Some(key),
                RowDescription::None | RowDescription::Dynamic(_) => None,
            },
            SearchDescription::Omit => None,
            SearchDescription::Key(key) => Some(key),
        }
    }
}

/// Every static preference descriptor slice across Settings, in canonical page order.
pub const GROUPS: &[&[PreferenceRow]] = &[
    pages::sidebar_nav::PREFERENCES,
    pages::general::MAIN_PREFERENCES,
    pages::general::TAIL_PREFERENCES,
    pages::timeline::PREFERENCES,
    pages::experimental::PREFERENCES,
    pages::appearance::PREFERENCES,
    // Network is desktop-only (`crate::shell::groups_with`), so its rows are too.
    #[cfg(not(target_arch = "wasm32"))]
    pages::network::PREFERENCES,
    pages::notifications::NOTIFY_PREFERENCES,
    pages::notifications::SOUND_PREFERENCES,
];

/// Iterates every static [`PreferenceRow`] descriptor without allocating.
pub fn all() -> impl Iterator<Item = &'static PreferenceRow> {
    GROUPS.iter().flat_map(|group| group.iter())
}

fn toggle_setting(sw: SwitchControl, write: fn(&mut Settings, bool), host: &mut dyn SettingsHost) {
    let next = !sw.current(host);
    crate::change_settings(host, |x| write(x, next));
}

fn toggle_host(sw: SwitchControl, write: fn(&mut dyn SettingsHost, bool), host: &mut dyn SettingsHost) {
    let next = !sw.current(host);
    write(host, next);
}

fn toggle_host_tx(sw: SwitchControl, write: fn(&mut dyn SettingsHost, bool, &mut Tx), host: &mut dyn SettingsHost, tx: &mut Tx) {
    let next = !sw.current(host);
    write(host, next, tx);
}

/// Renders one [`PreferenceRow`] unconditionally into `(target, El)`.
pub(crate) fn render_row<H: SettingsHost + PopupHost + 'static>(s: &H, p: &Pal, row: &PreferenceRow) -> (&'static str, El) {
    let title = row.title_text();
    let description = row.description_text(s);
    let control = match row.control {
        PreferenceControl::Switch(sw) => {
            let mut el = crate::switch(p, row.key.control, sw.current(s));
            if sw.label_static {
                el = el.label_static(title);
            }
            match sw.set {
                SwitchWrite::Setting(write) => el.on_press(move |host: &mut H| toggle_setting(sw, write, host)),
                SwitchWrite::Host(write) => el.on_press(move |host: &mut H| toggle_host(sw, write, host)),
                SwitchWrite::HostTx(write) => el.on_press(move |host: &mut H, tx: &mut Tx| toggle_host_tx(sw, write, host, tx)),
            }
        }
        PreferenceControl::Choice(ch) => pages::select_choice(s, p, row.key.control, title, &ch),
    };
    (row.key.target, crate::setting(p, row.key.target, title, &description, control))
}

/// Appends `row` to `out` when `row.is_visible(s)` holds.
pub(crate) fn push_row<H: SettingsHost + PopupHost + 'static>(s: &H, p: &Pal, row: &PreferenceRow, out: &mut Vec<(&'static str, El)>) {
    if row.is_visible(s) {
        out.push(render_row(s, p, row));
    }
}

/// Appends every visible row from `rows` to `out`, preserving declaration order.
pub(crate) fn push_rows<H: SettingsHost + PopupHost + 'static>(s: &H, p: &Pal, rows: &[PreferenceRow], out: &mut Vec<(&'static str, El)>) {
    for row in rows {
        push_row(s, p, row, out);
    }
}

/// Collects every visible row from `rows` into a `Vec`.
pub(crate) fn render_rows<H: SettingsHost + PopupHost + 'static>(s: &H, p: &Pal, rows: &[PreferenceRow]) -> Vec<(&'static str, El)> {
    let mut out = Vec::with_capacity(rows.len());
    push_rows(s, p, rows, &mut out);
    out
}
