//! Settings' pages (`settings/pages.ts` and the plugins' `SettingsPage`s), each a view the
//! two-pane shell (`shell.rs`) hosts beside its rail, and the pieces they share:
//! `.settings-tab-header`, `.settings-tab-body`, sections, lists, rows and their controls.

pub mod about;
pub mod appearance;
pub mod console_link;
pub mod experimental;
pub mod extensions;
pub mod general;
pub mod go_usage;
pub mod models;
pub mod notifications;
pub mod orchestrator;
pub mod plugin_update;
pub mod project;
pub mod project_extensions;
pub mod projects;
pub mod providers;
pub mod roles;
mod route;
pub mod secrets;
pub mod servers;
pub mod shortcuts;
pub mod sidebar_nav;
pub mod theme_picker;

pub mod timeline;
pub mod worktrees;

use opencode_i18n::t;
use opencode_ui::popup::{self, Menu, MenuButton as _, PopupHost};
use rune::{El, Icon, Key, KeyEvent, TextEdit, TextStyle, Tx, col, el, icon, row, rule, text};
use rune_kit::{Select, TextInput};
use rune_theme_opencode::icons as ic;
use opencode_ui::focus::FocusExt;
use opencode_ui::palette::{Pal, kit};
use opencode_ui::style::{UI, UI_MED};

use crate::host::SettingsHost;

pub use route::{ExtensionsTab, Page};

/// What the pages hold while Settings is open.
#[derive(Default)]
pub struct State {
    pub page: Page,
    /// Models' search (`settings-filter-search`).
    pub search: TextEdit,
    /// Providers folded shut on Models.
    pub collapsed: models::Folds,
    /// Pending provider expand/scroll/focus started from Providers' Console list.
    pub models_reveal: models::Reveal,
    /// Per-server cached global agent models and visible subagents (`opencode#69420`).
    pub roles: roles::State,
    /// Per-server write-only environment secrets (`opencode#68325`).
    pub secrets: secrets::State,
    /// Active drag-to-toggle paint state on Settings > Models (`opencode#67754`).
    pub models_paint: opencode_ui::model_paint::PaintTracker,

    /// Whether the OpenCode Console workspace provider list is expanded on Providers.
    pub console_expanded: bool,
    pub tab: ExtensionsTab,
    /// Server-wide Extensions page state (plugins, skills, Console sources, plugin update machine).
    pub extensions: extensions::State,
    /// The Connected row whose account menu, options or rename field is open on Providers.
    pub accounts: providers::Accounts,
    /// Per-server cached OpenCode Go usage allowance and popover state on Providers (`opencode#68413`).
    pub go_usage: go_usage::State,
    /// Settings search in the rail (`search.rs`).
    pub find: crate::search::Find,
    /// Appearance's three font fields, as typed.
    pub fonts: appearance::Fields,
    /// Appearance's theme picker popover with swatches and live preview (`opencode#67752`).
    pub theme_picker: theme_picker::State,
    /// About's wordmark, which scrambles each time the page shows.
    pub wordmark: about::Wordmark,
    /// About's third-party notices dialog state.
    pub about_notices: about::NoticesState,
    pub shortcuts: shortcuts::State,
    pub projects: projects::State,
    pub worktrees: worktrees::State,
    pub servers: servers::State,
    /// The server the per-server pages show, and their Retry while it can't be reached.
    pub server: servers::Scope,
    /// Preferences' Timeline section.
    pub timeline: timeline::State,
    /// A project's own pages.
    pub project: project::State,
    /// Explicit save state machine for the server-backed Settings › Experimental › MCP Apps toggle.
    pub mcp_apps: experimental::McpAppsState,
    /// Per-server Orchestrator and its Experimental switch's save.
    pub orchestrator: orchestrator::State,
}

impl State {
    /// True when Settings has in-flight background work (worktree delete timers or an armed
    /// unavailable-server retry probe) that must continue polling after Settings closes.
    pub fn has_background_work(&self) -> bool {
        self.worktrees.has_pending_work()
            || matches!(self.server.wait, servers::unavailable::Wait::Armed { .. })
            || matches!(self.mcp_apps, experimental::McpAppsState::Saving { .. })
            || matches!(self.orchestrator.save, orchestrator::Save::Saving { .. })
    }

    /// Takes focus out of every field on the pages.
    pub fn blur_fields(&mut self) {
        self.search.focused = false;
        self.accounts.blur();
        self.find.query.focused = false;
        self.fonts.blur();
        self.theme_picker.blur();
        self.shortcuts.filter.focused = false;
        self.projects.filter.focused = false;
        self.project.name.focused = false;
        self.project.startup.focused = false;
        self.project.rename.focused = false;
        self.secrets.blur();
    }
}

/// `.settings-tab-title`: 15 on 20 at 640.
pub const TITLE: TextStyle = TextStyle::new(15.0, 640.0).lh(20.0);
/// The page's description, on the base 24 line.
pub const DESCRIPTION: TextStyle = TextStyle::new(13.0, 440.0).lh(24.0);
/// `.settings-section-title` and a list's names: 13 on 16 at 530.
pub const NAME: TextStyle = TextStyle::new(13.0, 530.0).lh(16.0);
pub const NAME_REGULAR: TextStyle = TextStyle::new(13.0, 440.0).lh(16.0).tracking(-0.04);
pub const BODY: TextStyle = TextStyle::new(13.0, 440.0).lh(20.0);
pub const LINE: TextStyle = TextStyle::new(13.0, 440.0).lh(24.0);

/// Shows `page` (Desktop's `surface.select`): resets ephemeral page UI state and kicks off loads
/// for pages that read from the server.
pub fn show_page(host: &mut dyn SettingsHost, page: Page) {
    let server_key = host.settings_pages().server.key.clone();
    let page = if page == Page::Roles && !host.settings().model_roles() {
        Page::Models
    } else if page == Page::Orchestrator && !orchestrator::enabled(host) {
        Page::Experimental
    } else if page == Page::Secrets && host.env_secrets_flag(&server_key) == Some(false) {
        Page::General
    } else {
        page
    };
    if host.settings_pages().page == Page::Appearance {
        appearance::commit_terminal_font_on_leave(host);
    }
    let was_confirm = matches!(host.settings_pages().accounts, providers::Accounts::Confirm(_));
    let _ = host.settings_pages_mut().accounts.step(providers::Event::Close);
    if was_confirm {
        host.on_overlay_closed(crate::PROVIDER_REMOVAL_OVERLAY_ID);
    }
    // Leaving the page stops a recording (`page.synced`); the row just saved keeps its +.
    let _ = host.settings_pages_mut().shortcuts.capture.step(shortcuts::Event::Cancelled);
    host.settings_pages_mut().blur_fields();
    let key = host.settings_pages().server.key.clone();
    if page.per_server() && host.is_server_listed(&key) {
        host.switch_server(&key);
    }
    match &page {
        Page::Providers => {
            host.sync_catalogs(None);
            go_usage::load(host);
        }
        Page::Models => {
            host.sync_catalogs(None);
            if !host.settings().model_roles() {
                roles::load(host);
            }
        }
        Page::Roles => {
            host.sync_catalogs(None);
            roles::load(host);
        }
        Page::Orchestrator => orchestrator::show(host),
        Page::Experimental => orchestrator::load_active(host),
        Page::Secrets => {
            secrets::load(host);
        }
        Page::Extensions => {
            extensions::load(host);
        }
        Page::Appearance => {
            let fields = appearance::Fields::from(host.settings());
            host.settings_pages_mut().fonts = fields;
            host.refresh_custom_themes();
            #[cfg(target_arch = "wasm32")]
            opencode_ui::themes::retry_load();
        }
        #[cfg(target_arch = "wasm32")]
        Page::About => about::request_brush_on_open(host.waker()),
        Page::Servers => servers::load(host),
        Page::Worktrees => {
            host.settings_pages_mut().worktrees.filter = worktrees::Filter::All;
            worktrees::load(host);
        }
        Page::Project(dir, tab) => {
            let dir = dir.clone();
            project::load(host, &dir, *tab);
        }
        _ => {}
    }
    if host.settings_pages().page == Page::Providers && page != Page::Providers {
        go_usage::close(host);
    }
    if host.settings_pages().page == Page::Appearance && page != Page::Appearance {
        theme_picker::dispose(host);
    }
    if host.settings_pages().page == Page::Models && page != Page::Models {
        models::cancel_reveal(host);
        host.settings_pages_mut().models_paint.reset();
    }
    if host.settings_pages().page == Page::Secrets && page != Page::Secrets {
        host.settings_pages_mut().secrets.close_editor();
    }
    if host.settings_pages().page == Page::About {
        let now = host.clock();
        host.settings_pages_mut().wordmark.activate(false, now);
        about::close_notices(host);
    }
    host.settings_pages_mut().page = page;
    // Wake plugins contributing to the newly selected page synchronously so Frame N renders the
    // page (and any search reveal target) immediately without dropping `Tx::scroll_center`.
    if host.settings_open() {
        host.wake_settings_plugins();
    }
}

/// Navigates to `page` inside Settings, scrolling to top and starting the About scramble when appropriate.
pub fn open_page(host: &mut dyn SettingsHost, page: Page, tx: &mut Tx) {
    tx.instant();
    tx.scroll_to_instant("settings", 0.0, 0.0);
    crate::search::leave(host);
    let about = page == Page::About;
    show_page(host, page);
    if about {
        let now = host.clock();
        host.settings_pages_mut().wordmark.activate(true, now);
    }
}

/// `.settings-tab-header`: the title and its description, an action at the end.
pub fn header(p: &Pal, title: &str, description: &str) -> El {
    header_with(p, title, description, None)
}

/// [`header`] with the page's actions at its end, on the title's line.
#[inline(never)]
pub fn header_with(p: &Pal, title: &str, description: &str, actions: Option<El>) -> El {
    row()
        .key("settings-tab-header")
        .w_full()
        .gap(16.0)
        .child(
            col()
                .grow(1.0)
                .shrink()
                .min_w(0.0)
                .gap(4.0)
                .child(text(title.to_owned()).role("heading").level(1).font(TITLE).color(p.text))
                // `SettingsLayout` draws no description line for a page without one (a plugin's).
                .children((!description.is_empty()).then(|| text(description.to_owned()).font(DESCRIPTION).color(p.muted).w_full().wrap())),
        )
        .children(actions.map(|a| row().key("settings-tab-header-actions").h(20.0).gap(8.0).center_y().self_start().child(a)))
}

/// [`header`] with an action centred on the title and description (`settings-tab-header--stacked`).
pub fn header_beside(p: &Pal, title: &str, description: &str, action: El) -> El {
    header(p, title, description).center_y().child(action)
}

/// `.settings-section`: its title over its content, 16 pt apart.
pub fn section(p: &Pal, key: &str, title: Option<&str>, content: El) -> El {
    col()
        .key(key.to_owned())
        .w_full()
        .gap(16.0)
        .children(title.map(|t| text(t.to_owned()).role("heading").level(2).font(NAME).color(p.text)))
        .child(content)
}

/// `[data-component="settings-list"][data-variant="catalog"]`: a `layer-01` card with 8 pt
/// corners, a 0.5 pt `border-muted` ring inside and 16 pt in from each side; its rows split by
/// 0.5 pt `border-base` rules.
pub fn catalog(p: &Pal, key: &str, rows: Vec<El>) -> El {
    catalog_with(p, key, rows, true)
}

/// [`catalog`], its rules drawn by the card (`rules`) or by rows that hold their own.
#[inline(never)]
pub fn catalog_with(p: &Pal, key: &str, rows: Vec<El>, rules: bool) -> El {
    let n = rows.len();
    let mut list = col().key(key.to_owned()).w_full().px(16.0).radius(8.0).fill(p.layer1).box_shadow(Pal::ring_in(p.border_muted));
    for (at, r) in rows.into_iter().enumerate() {
        list = list.child(r);
        if rules && at + 1 < n {
            list = list.child(rule(0.5, p.border));
        }
    }
    list
}

/// A page: its sticky header over its body (`.settings-panel`, 4 pt in for the cards' rings).
pub fn page(p: &Pal, key: &str, header: El, body: El) -> El {
    page_with(p, key, header, body, false)
}

/// [`page`]; `sectioned` gives the body Desktop's `settings-tab-body--sectioned` 32 pt top.
#[inline(never)]
pub fn page_with(p: &Pal, key: &str, header: El, body: El, sectioned: bool) -> El {
    let fade = el()
        .key("settings-tab-header-fade")
        .pin(Some(0.0), None, Some(0.0), Some(-24.0))
        .h(24.0)
        .gradient(p.bg_base, p.bg_base.alpha(0.0));
    col()
        .key(key.to_owned())
        .w_full()
        .px(4.0)
        .child(
            col()
                .key("settings-tab-header-band")
                .w_full()
                .pt(if crate::compact() { 12.0 } else { 48.0 })
                .fill(p.bg_base)
                .sticky_top(0.0)
                .child(header)
                .child(fade),
        )
        .child(col().key(format!("{key}-body")).w_full().gap(32.0).pt(if sectioned { 32.0 } else { 24.0 }).pb(80.0).child(body))
}

type SelectPick = std::rc::Rc<dyn Fn(&mut dyn SettingsHost, &str, &mut Tx)>;

struct SelectSpec<'a> {
    key: &'a str,
    label: &'a str,
    options: Vec<(String, String, bool)>,
    current: &'a str,
    pick: SelectPick,
    highlight: Option<fn(&mut dyn SettingsHost, &str)>,
}

#[inline(never)]
fn enable_all_options(options: Vec<(String, String)>) -> Vec<(String, String, bool)> {
    options.into_iter().map(|(id, title)| (id, title, true)).collect()
}

#[inline(never)]
fn select_trigger_face(p: &Pal, key: &str, label: &str, options: &[(String, String, bool)], current: &str, open: bool) -> El {
    let shown = options.iter().find(|(id, _, _)| id == current).map_or_else(String::new, |(_, l, _)| l.clone());
    Select::new(key.to_owned(), &[shown.as_str()]).current(Some(&shown)).label(label.to_owned()).open(open).trigger(&kit(p))
}

/// Desktop's `Select` in a settings row.
pub fn select<H: SettingsHost + PopupHost + 'static>(
    s: &H,
    p: &Pal,
    key: &str,
    label: &str,
    options: Vec<(String, String)>,
    current: &str,
    pick: fn(&mut dyn SettingsHost, &str, &mut Tx),
) -> El {
    select_some(s, p, key, label, enable_all_options(options), current, pick)
}

/// [`select`] whose choices can be disabled (`(id, title, enabled)`).
pub fn select_some<H: SettingsHost + PopupHost + 'static>(
    s: &H,
    p: &Pal,
    key: &str,
    label: &str,
    options: Vec<(String, String, bool)>,
    current: &str,
    pick: fn(&mut dyn SettingsHost, &str, &mut Tx),
) -> El {
    select_with_highlight(s, p, SelectSpec { key, label, options, current, pick: std::rc::Rc::new(pick), highlight: None })
}

/// [`select`] with a capturing callback (e.g. bound to a specific server key).
pub(crate) fn select_cb<H: SettingsHost + PopupHost + 'static>(
    s: &H,
    p: &Pal,
    key: &str,
    label: &str,
    options: Vec<(String, String)>,
    current: &str,
    pick: impl Fn(&mut dyn SettingsHost, &str, &mut Tx) + Clone + 'static,
) -> El {
    select_with_highlight(s, p, SelectSpec { key, label, options: enable_all_options(options), current, pick: std::rc::Rc::new(pick), highlight: None })
}

pub(crate) fn select_choice<H: SettingsHost + PopupHost + 'static>(
    s: &H,
    p: &Pal,
    key: &str,
    label: &str,
    ch: &crate::preferences::ChoiceControl,
) -> El {
    let options = enable_all_options((ch.options)(s));
    let write = ch.set;
    select_with_highlight(
        s,
        p,
        SelectSpec {
            key,
            label,
            options,
            current: ch.current(s),
            pick: std::rc::Rc::new(move |host, id, tx| write.apply(host, id, tx)),
            highlight: ch.preview,
        },
    )
}

#[inline(never)]
fn build_select_menu(label: &str, options: &[(String, String, bool)], current: &str) -> Menu {
    Menu::picker_some(label.to_owned(), options.to_vec(), current).gap(6.0)
}

#[inline(never)]
fn select_with_highlight<H: SettingsHost + PopupHost + 'static>(s: &H, p: &Pal, spec: SelectSpec<'_>) -> El {
    let anchor = format!("{}-trigger", spec.key);
    let open = s.popup().open_at(&anchor);
    let trigger = select_trigger_face(p, spec.key, spec.label, &spec.options, spec.current, open);
    let (label, options, current, pick, highlight, anchor_key) =
        (spec.label.to_owned(), spec.options, spec.current.to_owned(), spec.pick, spec.highlight, anchor.clone());
    trigger.menu_button(anchor_key, move |s: &mut H, tx: &mut Tx| {
        let menu = build_select_menu(&label, &options, &current);
        let pick = pick.clone();
        popup::open(s, menu, anchor.clone(), tx, move |s: &mut H, picked, tx| {
            if let Some(id) = picked {
                tx.instant();
                pick(s, id, tx);
            }
        });
        if let Some(cb) = highlight {
            popup::set_highlight(s, move |s: &mut H, id: &str| cb(s, id));
        }
    })
}

fn clear_filter_field(s: &mut dyn SettingsHost, field: fn(&mut State) -> &mut TextEdit, tx: &mut Tx) {
    tx.instant();
    let e = field(s.settings_pages_mut());
    *e = TextEdit::new("");
    e.focused = true;
}

fn filter_field_escape(s: &mut dyn SettingsHost, field: fn(&mut State) -> &mut TextEdit, ev: &KeyEvent, tx: &mut Tx) -> bool {
    if ev.key != Key::Escape {
        return false;
    }
    tx.instant();
    let e = field(s.settings_pages_mut());
    if !e.text.is_empty() {
        *e = TextEdit::new("");
        e.focused = true;
    } else {
        e.focused = false;
    }
    true
}

/// Type-to-search for pages using [`filter_field`] (`SettingsSearchField`, `search-field.tsx:35-56`):
/// typing a printable character on Models, Shortcuts, or searchable Projects appends it and focuses the filter.
pub(crate) fn filter_page_key(s: &mut dyn SettingsHost, ev: &KeyEvent, tx: &mut Tx) -> bool {
    let Key::Text(t) = &ev.key else { return false };
    if ev.mods.cmd || ev.mods.ctrl || ev.mods.alt || ev.mods.logo || t.trim().is_empty() || tx.focused().is_some() {
        return false;
    }
    let st = s.settings_pages();
    let any_focused = st.search.focused || st.projects.filter.focused || st.shortcuts.filter.focused || st.find.query.focused;
    if any_focused || st.shortcuts.capture.is_capturing() || st.shortcuts.capture.is_conflicting() {
        return false;
    }
    let f = match st.page {
        Page::Models => &mut s.settings_pages_mut().search,
        Page::Projects if projects::searchable(s) => &mut s.settings_pages_mut().projects.filter,
        Page::Shortcuts => &mut s.settings_pages_mut().shortcuts.filter,
        _ => return false,
    };
    tx.instant();
    let text = format!("{}{t}", f.text);
    *f = TextEdit::new(&text);
    f.focused = true;
    true
}

#[inline(never)]
pub(crate) fn filter_clear_face(p: &Pal, inset_right: bool) -> El {
    let b = row().key("clear").role("button").label_static(t!("common.clear")).size(20.0, 20.0).center().radius(4.0)
        .hover(p.hover).press(p.pressed).focus_inset(p).child(icon(&ic::XMARK_SMALL, 16.0).color(p.icon_muted));
    if inset_right { b.mr(-4.0) } else { b }
}

#[inline(never)]
fn filter_input_face(p: &Pal, key: &str, placeholder: &str, edit: &TextEdit) -> El {
    opencode_ui::style::field(edit, NAME_REGULAR).key(format!("{key}-input")).single_line().grow(1.0).shrink().min_w(0.0)
        .color(p.text).placeholder(placeholder.to_owned(), p.faint).caret(p.text, p.selection)
        .selection_style(p.field_selection).label(placeholder.to_owned())
}

#[inline(never)]
pub(crate) fn filter_box(p: &Pal, key: &str, focused: bool, typed: bool, input: El, clear: Option<El>, trailing: Option<El>) -> El {
    let (pr, gap) = if trailing.is_some() { (6.0, 6.0) } else { (8.0, 8.0) };
    let mut box_el = row().key(key.to_owned()).w_full().h(36.0).pr(pr).gap(gap).center_y().radius(6.0)
        .fill(if focused || typed { p.layer2 } else { p.search_bg }).hover(p.layer2)
        .child(el().pl(16.0).child(icon(&ic::MAGNIFYING_GLASS, 16.0).color(p.icon_muted)))
        .child(input).children(clear).children(trailing);
    if focused {
        box_el = box_el.box_shadow(rune::Shadow { spread: 1.0, color: p.v2.border_focus, inset: true, ..rune::Shadow::default() });
    }
    el().w_full().px(1.0).child(box_el)
}

/// `.settings-tab-search.settings-filter-search` (`SettingsSearchField`, `settings.css:2092-2120`,
/// `text-input.css:101-175`): 1 pt side inset, 36 pt tall, `layer-02` at 60%, glass 16 pt in,
/// 1 pt focus border, clear button once typed, Escape clears then blurs (`search-field.tsx:66-86`).
#[inline(never)]
pub fn filter_field<H: SettingsHost + 'static>(p: &Pal, key: &str, placeholder: &str, edit: &TextEdit, field: fn(&mut State) -> &mut TextEdit) -> El {
    filter_field_with::<H>(p, key, placeholder, edit, field, None)
}

#[inline(never)]
pub(crate) fn filter_field_with<H: SettingsHost + 'static>(p: &Pal, key: &str, placeholder: &str, edit: &TextEdit, field: fn(&mut State) -> &mut TextEdit, trailing: Option<El>) -> El {
    let typed = !edit.text.is_empty();
    let clear = typed.then(|| filter_clear_face(p, trailing.is_none()).on_press(move |s: &mut H, tx: &mut Tx| clear_filter_field(s, field, tx)));
    let input = filter_input_face(p, key, placeholder, edit)
        .on_edit(move |s: &mut H| field(s.settings_pages_mut()))
        .on_input_change(|_: &mut H, tx: &mut Tx| tx.instant())
        .on_input_key(move |s: &mut H, ev, tx| filter_field_escape(s, field, ev, tx))
        .on_focus_change(|s: &mut H, focused, tx| { if focused { shortcuts::cancel_on_input_focus(s, tx); } });
    filter_box(p, key, edit.focused, typed, input, clear, trailing)
}

/// `TextInput appearance="base"` at 220 pt, in its own font, as Appearance's font rows have it.
#[allow(clippy::too_many_arguments)]
pub fn text_field<H: SettingsHost + 'static>(
    p: &Pal,
    key: &str,
    label: &str,
    placeholder: &str,
    edit: &TextEdit,
    style: TextStyle,
    field: fn(&mut State) -> &mut TextEdit,
    change: fn(&mut dyn SettingsHost, &mut Tx),
) -> El {
    text_field_inner::<H>(p, key, label, placeholder, edit, style, field, change, None)
}

#[allow(clippy::too_many_arguments)]
pub fn text_field_with_commit<H: SettingsHost + 'static>(
    p: &Pal,
    key: &str,
    label: &str,
    placeholder: &str,
    edit: &TextEdit,
    style: TextStyle,
    field: fn(&mut State) -> &mut TextEdit,
    change: fn(&mut dyn SettingsHost, &mut Tx),
    commit: fn(&mut dyn SettingsHost, &mut Tx),
) -> El {
    text_field_inner::<H>(p, key, label, placeholder, edit, style, field, change, Some(commit))
}

#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn text_field_inner<H: SettingsHost + 'static>(
    p: &Pal,
    key: &str,
    label: &str,
    placeholder: &str,
    edit: &TextEdit,
    style: TextStyle,
    field: fn(&mut State) -> &mut TextEdit,
    change: fn(&mut dyn SettingsHost, &mut Tx),
    commit: Option<fn(&mut dyn SettingsHost, &mut Tx)>,
) -> El {
    let input = TextInput::new(edit)
        .placeholder(placeholder.to_owned())
        .label(label.to_owned())
        .width(if crate::rows_wrap() { None } else { Some(220.0) })
        .text_style(style)
        .height(28.0)
        .selection_style(p.field_selection)
        .on_edit(move |s: &mut H| field(s.settings_pages_mut()))
        .on_change(move |s: &mut H, tx: &mut Tx| change(s, tx));
    let built = match commit {
        Some(commit) => input
            .on_submit(move |s: &mut H, tx: &mut Tx| commit(s, tx))
            .on_blur(move |s: &mut H, tx: &mut Tx| commit(s, tx))
            .build(&kit(p)),
        None => input.build(&kit(p)),
    };
    built.key(key.to_owned())
}

type GhostPress = Box<dyn Fn(&mut dyn SettingsHost, &mut Tx)>;
type GhostMenuPress<H> = Box<dyn Fn(&mut H, &mut Tx)>;

#[inline(never)]
fn attach_ghost_press<H: SettingsHost + 'static>(b: El, press: GhostPress) -> El {
    b.on_press(move |s: &mut H, tx: &mut Tx| {
        tx.instant();
        press(s, tx);
    })
}

#[inline(never)]
fn attach_ghost_menu<H: SettingsHost + PopupHost + 'static>(b: El, key: String, press: GhostMenuPress<H>) -> El {
    b.menu_button(key, move |s: &mut H, tx: &mut Tx| {
        tx.instant();
        press(s, tx);
    })
}

/// `button-v2` ghost or ghost-muted with an optional leading icon.
pub fn ghost_button<H: SettingsHost + 'static>(
    p: &Pal,
    key: &str,
    label: &str,
    glyph: Option<&'static Icon>,
    muted: bool,
    enabled: bool,
    press: impl Fn(&mut dyn SettingsHost, &mut Tx) + 'static,
) -> El {
    let b = ghost_face(p, key, label, glyph, muted, enabled, false);
    if !enabled { return b; }
    attach_ghost_press::<H>(b, Box::new(press))
}

/// [`ghost_button`] as a menu's trigger: while its menu is open it keeps the pressed fill.
#[allow(clippy::too_many_arguments)]
pub fn ghost_menu_button<H: SettingsHost + PopupHost + 'static>(
    p: &Pal,
    key: &str,
    label: &str,
    glyph: Option<&'static Icon>,
    muted: bool,
    enabled: bool,
    open: bool,
    press: impl Fn(&mut H, &mut Tx) + 'static,
) -> El {
    let b = ghost_face(p, key, label, glyph, muted, enabled, open);
    if !enabled { return b; }
    attach_ghost_menu::<H>(b, key.to_owned(), Box::new(press))
}

#[inline(never)]
fn ghost_face(p: &Pal, key: &str, label: &str, glyph: Option<&'static Icon>, muted: bool, enabled: bool, open: bool) -> El {
    let ink = if muted && !open { p.muted } else { p.text };
    let glyph_ink = if open { p.icon } else { p.icon_muted };
    let b = row()
        .key(key.to_owned())
        .role("button")
        .label(label.to_owned())
        .h(28.0)
        // `button-v2[data-size="normal"]` uses `--button-v2-inset: 11px` with or without a leading icon (`button.css:41-75`).
        .px(11.0)
        .gap(6.0)
        .center_y()
        .radius(6.0)
        .children(glyph.map(|g| icon(g, 16.0).color(glyph_ink)))
        .child(text(label.to_owned()).font(if muted { UI } else { UI_MED }.features("\"tnum\"")).color(ink));
    if !enabled {
        // `[data-component="button-v2"][data-variant="ghost|ghost-muted"]:disabled` (`button.css:256-297`).
        return b.disabled(true).opacity(0.5).hit().cursor(rune::Cursor::NotAllowed);
    }
    // `button.css:242-254, 273-287`: `[data-expanded]` suppresses `:hover` so an open menu trigger
    // does not double-composite the hover wash over `simple-overlay-pressed`.
    let b = b.focus_default(p);
    if open { b.fill(p.pressed) } else { b.hover(p.hover).press(p.pressed) }
}

/// `SettingsSearchEmpty`: centred "No results for" and the query in quotes (`search.css:62-66`).
pub fn no_results(p: &Pal, key: &str, query: &str) -> El {
    row().key(key.to_owned()).w_full().h(28.0).px(18.0).gap(4.0).center().children(no_results_words(p, query))
}

/// `.settings-tab-search-empty` (`settings.css:1405-1417`): centered empty state for page filters.
pub fn tab_no_results(p: &Pal, key: &str, query: &str) -> El {
    row().key(key.to_owned()).w_full().py(48.0).px(24.0).gap(4.0).center().children(no_results_words(p, query))
}

/// `settings.search.empty`'s words, muted, around the query in quotes, which truncates.
pub fn no_results_words(p: &Pal, query: &str) -> Vec<El> {
    let quoted = t!("settings.search.empty.query", query = query.trim());
    opencode_i18n::parts(t!("settings.search.empty"))
        .filter_map(|part| match part {
            opencode_i18n::Part::Text(words) => (!words.trim().is_empty()).then(|| text(words.trim().to_owned()).font(NAME_REGULAR).color(p.muted)),
            opencode_i18n::Part::Arg(_) => Some(text(quoted.clone()).font(NAME_REGULAR).color(p.text).truncate()),
        })
        .collect()
}

/// Compact hash key for palette and readability state shared across Settings memos.
pub(crate) fn pal_key(p: &Pal) -> (usize, u64, bool, bool, bool, u16) {
    (p.theme, p.generation, p.dark, p.forced, p.readable, opencode_ui::readability::stamp())
}

/// Resolves the effective page rendered by [`view`], folding disabled gated pages to their
/// fallbacks (`Roles -> Models`, `Secrets -> General`).
pub(crate) fn resolved_page(s: &dyn SettingsHost) -> Page {
    let st = s.settings_pages();
    if st.page == Page::Roles && !s.settings().model_roles() {
        Page::Models
    } else if st.page == Page::Orchestrator && !orchestrator::enabled(s) {
        Page::Experimental
    } else if st.page == Page::Secrets && s.env_secrets_flag(&st.server.key) == Some(false) {
        Page::General
    } else {
        st.page.clone()
    }
}

/// Whether `page` embeds plugin-contributed surfaces whose internal revisions live outside
/// `SettingsHost`'s tracked cells (`General`, `Servers`, `Extensions`, `Plugin`).
pub(crate) fn page_uses_plugin_surfaces(page: &Page) -> bool {
    matches!(page, Page::General | Page::Servers | Page::Extensions | Page::Plugin(_))
}

#[inline(never)]
fn unavailable_page_meta(s: &dyn SettingsHost, page: &Page) -> Option<(&'static str, &'static str, &'static str)> {
    if !page.per_server() || servers::inventory::selected(s).availability.pages_connection().is_some() {
        return None;
    }
    Some(match page {
        Page::Providers => ("settings-providers-page", t!("settings.providers.title"), t!("settings.providers.description")),
        Page::Models => ("settings-models-page", t!("settings.models.title"), t!("settings.models.description")),
        Page::Roles => ("settings-roles-page", t!("settings.roles.title"), t!("settings.roles.description")),
        Page::Orchestrator => ("settings-orchestrator-page", t!("rune.settings.orchestrator.title"), t!("rune.settings.orchestrator.description")),
        Page::Secrets => ("settings-secrets-page", t!("settings.secrets.title"), t!("settings.secrets.description")),
        Page::Extensions => ("settings-extensions-page", t!("settings.tab.extensions"), t!("settings.extensions.description")),
        Page::Worktrees => ("settings-workspaces-page", t!("settings.tab.workspaces"), t!("settings.workspaces.description")),
        _ => ("settings-projects-page", t!("settings.projects.title"), t!("settings.projects.description")),
    })
}

/// The content of the open page: a per-server page of a server that can't be reached shows
/// `SettingsServerUnavailable` under its own header.
pub fn view<H: SettingsHost + PopupHost + 'static>(s: &H, p: &Pal) -> El {
    let page = resolved_page(s);
    if let Some((key, title, description)) = unavailable_page_meta(s, &page) {
        return servers::unavailable::view(s, p, key, title, description);
    }
    match &page {
        Page::Providers => providers::view(s, p),
        Page::Models => models::view(s, p),
        Page::Roles => roles::view(s, p),
        Page::Orchestrator => orchestrator::view(s, p),
        Page::Secrets => secrets::view(s, p),
        Page::Extensions => extensions::view(s, p),
        Page::Projects => projects::view(s, p),
        Page::Worktrees => worktrees::view(s, p),
        Page::General => general::view(s, p),
        Page::Appearance => appearance::view(s, p),
        Page::Notifications => notifications::view(s, p),
        Page::Shortcuts => shortcuts::view(s, p),
        Page::Servers => servers::view(s, p),
        Page::Experimental => experimental::view(s, p),
        Page::About => about::view(s, p),
        Page::Plugin(id) => plugin_page(s, p, id),
        Page::Project(dir, tab) => project::view(s, p, dir, *tab),
    }
}

/// A plugin's own page: its title, description, optional header actions, and body.
fn plugin_page(s: &dyn SettingsHost, p: &Pal, id: &str) -> El {
    let (title, description, body, actions) = s.plugin_page_view(p, id).unwrap_or_else(|| (id.to_owned(), String::new(), el(), None));
    page_with(p, &format!("settings-{}-page", id.rsplit('.').next().unwrap_or(id)), header_with(p, &title, &description, actions), body, true)
}

/// `row` with the settings search's highlight behind it once a result revealed `target`.
pub fn revealable(s: &dyn SettingsHost, p: &Pal, target: &str, inset: f32, row: El) -> El {
    revealed(p, crate::search::reveal_of(s, target), inset, row)
}

/// [`revealable`] given the search's highlight on the row (`None` when it has none).
pub fn revealed(p: &Pal, lit: Option<bool>, inset: f32, row: El) -> El {
    let fade = rune::Curve::tween(1.8, rune::Easing::cubic(0.0, 0.0, 0.58, 1.0));
    let mark = el()
        .key("search-reveal")
        .pin(Some(-inset), Some(0.0), Some(-inset), Some(0.0))
        .radius(6.0)
        .fill(p.layer3)
        .opacity(if lit == Some(true) { 1.0 } else { 0.0 })
        .opacity_motion(if lit == Some(true) { rune::Anim::INSTANT } else { fade.into() });
    col().w_full().child(mark).child(row)
}

/// Rows keyed by their search target, each able to show the search's highlight.
pub fn rows(s: &dyn SettingsHost, p: &Pal, inset: f32, rows: Vec<(&str, El)>) -> Vec<El> {
    rows.into_iter().map(|(target, r)| revealable(s, p, target, inset, r)).collect()
}
