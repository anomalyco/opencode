//! The Settings screen (`settings/shell.tsx`, `navigation.tsx`, `settings.css`): the rail of
//! pages beside the open page. At 1008 pt and wider the two sit where Home's columns do, centred
//! in 1056 with 24 pt gutters (a 256 pt rail, and a 728 pt page column 28 past it whose cards
//! are Home's 720); from 800 the rail narrows to 240; below that the rail gives way to a bar with Back and the page menu. The
//! whole screen scrolls, the rail holding at its top, so the wheel anywhere moves the page.

use std::cell::OnceCell;

use opencode_i18n::t;
use opencode_ui::focus::FocusExt;
use opencode_ui::popup::{self, Item, Menu, MenuButton as _, PopupHost};
use rune::{Color, Drag, El, Phase, PointerButton, Tx, col, el, icon, row, text};
use rune_theme_opencode::icons as ic;
use opencode_ui::palette::Pal;

use crate::host::{PluginPageMeta, PluginSearchItem, ServerEntry, SettingsHost};
use crate::pages::{self, Page};
use crate::search;

/// `tabs-v2-trigger`: 13 on 16 at 440, -0.04 tracking.
const TAB: rune::TextStyle = opencode_ui::style::UI;
const BACK: rune::TextStyle = opencode_ui::style::UI;
/// A page row's hover lands immediately with no hover fade.
const NAV_FADE: rune::Anim = opencode_ui::style::INSTANT;

/// Lazy per-frame host snapshots shared across `view`, region input stamps, and search so a
/// single frame allocates each `SettingsHost` listing at most once.
#[derive(Default)]
struct FrameData {
    servers: OnceCell<Vec<ServerEntry>>,
    plugin_pages: OnceCell<Vec<PluginPageMeta>>,
    plugin_search: OnceCell<Vec<PluginSearchItem>>,
}

impl FrameData {
    fn servers(&self, s: &dyn SettingsHost) -> &[ServerEntry] {
        self.servers.get_or_init(|| s.servers_inventory())
    }

    fn plugin_pages(&self, s: &dyn SettingsHost) -> &[PluginPageMeta] {
        self.plugin_pages.get_or_init(|| s.plugin_pages())
    }

    fn plugin_search(&self, s: &dyn SettingsHost) -> &[PluginSearchItem] {
        self.plugin_search.get_or_init(|| s.plugin_search_entries())
    }

    fn multiple_servers(&self, s: &dyn SettingsHost) -> bool {
        // `pages::servers::inventory::list` only appends a single fallback when empty.
        self.servers(s).len() > 1
    }

    fn search_snapshot(&self) -> search::Snapshot<'_> {
        search::Snapshot {
            servers: self.servers.get().map(Vec::as_slice),
            plugin_pages: self.plugin_pages.get().map(Vec::as_slice),
            plugin_search: self.plugin_search.get().map(Vec::as_slice),
        }
    }
}

/// `RootSettings`'s groups: client preferences, server pages, plugin pages and about.
pub fn groups(s: &dyn SettingsHost) -> Vec<Vec<Page>> {
    let plugin_pages = s.plugin_pages();
    groups_with(s, &plugin_pages)
}

/// Like [`groups`], reusing a pre-fetched `plugin_pages` slice.
pub(crate) fn groups_with(s: &dyn SettingsHost, plugin_pages: &[PluginPageMeta]) -> Vec<Vec<Page>> {
    let mut app = vec![Page::General, Page::Appearance, Page::Chat, Page::Notifications, Page::Shortcuts];
    let mut workspace = vec![Page::Providers, Page::Models, Page::Extensions, Page::Projects];
    if pages::devices::link_enabled(s) {
        app.push(Page::Link);
    } else {
        workspace.push(Page::Link);
    }
    let mut tools = vec![Page::Terminal];
    let mut last = Vec::new();
    for p in plugin_pages {
        if p.in_about_group {
            last.push(Page::Plugin(p.id.clone()));
        } else if p.in_server_group {
            workspace.push(Page::Plugin(p.id.clone()));
        } else {
            tools.push(Page::Plugin(p.id.clone()));
        }
    }
    last.extend([Page::Experimental, Page::About]);
    [app, workspace, tools, last].into_iter().filter(|group| !group.is_empty()).collect()
}

/// Whether a built-in Settings page is included in [`groups_with`].
fn is_builtin_page_visible(_s: &dyn SettingsHost, page: &Page) -> bool {
    matches!(
        page,
        Page::General
            | Page::Appearance
            | Page::Chat
            | Page::Notifications
            | Page::Shortcuts
            | Page::Providers
            | Page::Models
            | Page::Extensions
            | Page::Projects
            | Page::Link
            | Page::Terminal
            | Page::Experimental
            | Page::About
    )
}

fn page_in_groups(s: &dyn SettingsHost, page: &Page, plugin_pages: &[PluginPageMeta]) -> bool {
    match page {
        Page::Plugin(id) => plugin_pages.iter().any(|p| p.id == *id),
        other => is_builtin_page_visible(s, other),
    }
}

/// A page's name in the rail.
pub fn label(s: &dyn SettingsHost, page: &Page) -> String {
    match page {
        Page::Plugin(id) => s.plugin_pages().into_iter().find(|p| p.id == *id).map_or_else(|| id.clone(), |p| p.title),
        Page::Link => pages::devices::page_label(pages::devices::link_enabled(s), pages::servers::count(s) > 1).to_owned(),
        other => other.tab_label().to_owned(),
    }
}

fn label_with(s: &dyn SettingsHost, page: &Page, frame: &FrameData) -> String {
    match page {
        Page::Plugin(id) => frame.plugin_pages(s).iter().find(|p| p.id == *id).map_or_else(|| id.clone(), |p| p.title.clone()),
        Page::Link => pages::devices::page_label(pages::devices::link_enabled(s), frame.multiple_servers(s)).to_owned(),
        other => other.tab_label().to_owned(),
    }
}

fn glyph_with(s: &dyn SettingsHost, page: &Page, frame: &FrameData) -> rune::IconSource {
    match page {
        Page::Plugin(id) => frame.plugin_pages(s).iter().find(|p| p.id == *id).map_or_else(|| (&ic::EXTENSIONS).into(), |p| p.icon.clone()),
        Page::Link => pages::devices::page_icon(pages::devices::link_enabled(s)).into(),
        other => other.icon().into(),
    }
}

trait ShellViewOps {
    fn content_region(&self, p: &Pal, page: &Page, frame: &FrameData) -> El;
    fn narrow_bar(&self, p: &Pal, inset: f32, frame: &FrameData) -> El;
    fn search_field(&self, p: &Pal, narrow: bool) -> El;
    fn search_results(&self, p: &Pal, snap: &search::Snapshot<'_>) -> El;
    fn nav(&self, p: &Pal, width: f32, height: f32, frame: &FrameData) -> El;
    fn wire_key_preview(&self, root: El) -> El;
}

impl<H: SettingsHost + PopupHost + 'static> ShellViewOps for H {
    fn content_region(&self, p: &Pal, page: &Page, frame: &FrameData) -> El {
        content_region(self, p, page, frame)
    }

    fn narrow_bar(&self, p: &Pal, inset: f32, frame: &FrameData) -> El {
        narrow_bar(self, p, inset, frame)
    }

    fn search_field(&self, p: &Pal, narrow: bool) -> El {
        search::field(self, p, narrow)
    }

    fn search_results(&self, p: &Pal, snap: &search::Snapshot<'_>) -> El {
        search::results_with(self, p, snap)
    }

    fn nav(&self, p: &Pal, width: f32, height: f32, frame: &FrameData) -> El {
        nav(self, p, width, height, frame)
    }

    fn wire_key_preview(&self, root: El) -> El {
        root.on_key_preview(|s: &mut H, ev, tx| pages::shortcuts::preview_key(s, ev, tx))
    }
}

/// The screen at `width` points: the rail and the page, or the narrow layout.
pub fn view<H: SettingsHost + PopupHost + 'static>(s: &H, p: &Pal, size: (f32, f32)) -> El {
    view_inner(s, s, p, size)
}

#[inline(never)]
fn view_inner(s: &dyn SettingsHost, ops: &dyn ShellViewOps, p: &Pal, (width, height): (f32, f32)) -> El {
    // `.settings-panel` (`padding-inline: 4px`) is the rows' container.
    let narrow = width > 0.0 && width < 800.0;
    crate::note_panel_width(if narrow { width - 8.0 } else { 0.0 }, s.narrow_sm());
    let frame = FrameData::default();
    let resolved = pages::resolved_page(s);
    let content = ops.content_region(p, &resolved, &frame);
    // The whole screen scrolls with no bar, as Desktop hides it.
    let screen = |inner: El| {
        opencode_ui::scroller::scroller("settings").hidden(
            col()
                .role("region")
                .label_static(t!("command.category.settings"))
                .focusable(true)
                .tab_index(-1)
                .no_focus_ring()
                .scroll_margin(16.0)
                .w_full()
                .grow(1.0)
                .shrink()
                .min_h(0.0),
            inner,
        )
    };
    let page_root = || ops.wire_key_preview(col().key("settings-page").w_full().grow(1.0).shrink().min_h(0.0));

    if narrow {
        // `--settings-mobile-inner-inset`: 8 in a narrow window, else 16 (`settings.css:33`).
        let inset = if s.narrow() { 8.0 } else { 16.0 };
        let bar = ops.narrow_bar(p, inset, &frame);
        let field = col().key("settings-search-list").w_full().child(ops.search_field(p, true));
        let field = if search::active(s) && !s.settings_pages().find.collapsed_narrow {
            let snap = frame.search_snapshot();
            field.child(ops.search_results(p, &snap).max_h((height - 96.0).max(120.0)))
        } else {
            field
        };
        return page_root()
            .child(bar)
            .child(col().key("settings-sidebar").w_full().px(inset).py(8.0).child(field))
            // The page sits at the wide layout's path (`#0/#0/settings-content`), so a control keeps
            // keyboard focus while a layout switch or zoom moves the screen across 800.
            .child(screen(row().w_full().px(inset).child(row().w_full().child(col().key("settings-content").w_full().min_w(0.0).child(content)))));
    }
    // `settings.css` (opencode#65998): at 1008+ Settings lines up with Home's 1056 box centred
    // with 24 of padding each side (256 rail, content 28 past it and -4 into the end gutter so
    // cards span Home's 720 sessions column). Across 800..1008 interpolate smoothly so resizing
    // never snaps by 28 pt.
    let t = if width <= 0.0 { 1.0 } else { ((width - 800.0) / (1008.0 - 800.0)).clamp(0.0, 1.0) };
    let rail_w = 240.0 + 16.0 * t;
    let pad_start = 0.0;
    let pad_end = 12.0;
    let margin = (12.0 + 16.0 * t, -4.0 * t);
    let nav_w = rail_w - pad_start - pad_end;
    let nav_inputs = nav_region_inputs(s, p, nav_w, height, &frame);
    let rail = col()
        .key("settings-sidebar")
        .w(rail_w)
        .pt(50.0)
        .pb(48.0)
        .pl(pad_start)
        .pr(pad_end)
        .sticky_top(0.0)
        .child(rune::region_with("settings-nav", nav_inputs, || {
            ops.nav(p, nav_w, height, &frame)
        }));
    let mut page = col()
        .key("settings-content")
        .grow(1.0)
        .shrink()
        .min_w(0.0)
        .max_w(728.0)
        .ml(margin.0)
        .mr(margin.1);
    if tabpanel_visible(s) {
        let rail_page = resolved.rail_page();
        let has_tab = matches!(resolved, Page::Project(..))
            || page_in_groups(s, rail_page, frame.plugin_pages(s));
        if has_tab {
            page = page
                .role("tabpanel")
                .labelled_by(format!("settings-nav-{}", rail_page.id()));
        }
    }
    let page = page.child(content);
    page_root()
        // `padding-inline: max(24px, calc((100% - 1056px) / 2 + 24px))`.
        .child(screen(row().w_full().px(24.0).justify_center().child(row().w_full().max_w(1056.0 - 48.0).items_start().child(rail).child(page))))
}

/// Isolates non-plugin Settings pages inside `rune::region_with("settings-content-body", ...)`
/// so background plugin ticks (such as `plugin:updater` advancing `settings_surfaces_version`)
/// reuse the built page without rebuilding heavy native pages like Models or Shortcuts.
fn content_region<H: SettingsHost + PopupHost + 'static>(s: &H, p: &Pal, page: &Page, frame: &FrameData) -> El {
    if pages::page_uses_plugin_surfaces(page) {
        return col().key("settings-content-body").w_full().child(pages::view(s, p));
    }
    let inputs = content_region_inputs(s, p, page, frame);
    // Omit inner `.key(...)`: `rune::region_with` keys the returned wrapper with `"settings-content-body"`.
    rune::region_with("settings-content-body", inputs, || col().w_full().child(pages::view(s, p)))
}

/// Untracked inputs for `"settings-content-body"`: palette/readability, wrap/compact layout,
/// locale, scale, pointer mode, per-server inventory/availability, keymap overrides, plugin
/// command catalog epoch, font epoch, theme registry generation, worktree sandboxes, minute
/// timestamps, scroller gutters, and About metadata.
fn content_region_inputs(s: &dyn SettingsHost, p: &Pal, page: &Page, frame: &FrameData) -> u64 {
    use std::hash::{DefaultHasher, Hash, Hasher};

    use opencode_servers::settings::Availability;

    let mut h = DefaultHasher::new();
    (
        pages::pal_key(p),
        (crate::rows_wrap(), crate::compact()),
        opencode_i18n::locale().id(),
        opencode_ui::scroller::device_scale().to_bits(),
        (opencode_ui::style::touch_controls(), opencode_ui::style::hover_none(), opencode_ui::style::settled_software()),
        page,
    )
        .hash(&mut h);
    if page.per_server() {
        (s.local_server_disabled(), s.local_server_forced_disabled(), s.can_toggle_local_server()).hash(&mut h);
        let servers = frame.servers(s);
        servers.len().hash(&mut h);
        for srv in servers {
            let avail = match &srv.availability {
                Availability::Ready { health, .. } => (0u8, None, health.as_ref()),
                Availability::Starting => (1u8, None, None),
                Availability::Unauthorized { .. } => (2u8, None, None),
                Availability::Unreachable { reason, .. } => (3u8, Some(*reason), None),
            };
            (&srv.key, &srv.name, srv.connection.as_ref().map(|c| c.is_local_builtin()), avail).hash(&mut h);
        }
    }
    match page {
        Page::Providers => s.now_minute_ms().hash(&mut h),
        Page::Worktrees => (opencode_kit::model::project_sandboxes_version(), s.now_minute_ms()).hash(&mut h),
        Page::Link => {
            (s.settings_pages().devices.stamp(), pages::devices::link_enabled(s), s.now_minute_ms()).hash(&mut h);
            for srv in frame.servers(s) {
                s.devices_flag(&srv.key).hash(&mut h);
            }
        }
        Page::Project(_, tab) => {
            opencode_kit::model::project_sandboxes_version().hash(&mut h);
            match tab {
                pages::project::Tab::General => rune::text::font_epoch().hash(&mut h),
                pages::project::Tab::Worktrees => s.now_minute_ms().hash(&mut h),
                pages::project::Tab::Extensions => {}
            }
        }
        Page::Appearance => (
            opencode_ui::themes::generation(),
            opencode_ui::scroller::gutter("settings-theme-picker-scroll") > 0.0,
            s.narrow(),
            s.active_renderer(),
            s.is_settled_software(),
            s.hardware_gpu(),
        )
            .hash(&mut h),
        Page::Chat => (
            s.narrow(),
            s.is_settled_software(),
            s.server_directory(),
            opencode_ui::keymap::overrides::version(),
        )
            .hash(&mut h),
        Page::Terminal => (
            opencode_ui::keymap::overrides::version(),
            rune::text::font_epoch(),
            &s.settings_pages().server.key,
        )
            .hash(&mut h),
        Page::Shortcuts => (
            opencode_ui::keymap::overrides::version(),
            s.commands_catalog_version(),
            rune::text::font_epoch(),
        )
            .hash(&mut h),
        Page::Experimental => opencode_ui::keymap::overrides::version().hash(&mut h),
        Page::About => {
            let info = s.about_info();
            (
                &info.version,
                info.other_contributors,
                opencode_ui::scroller::gutter("settings-about-notices") > 0.0,
            )
                .hash(&mut h);
        }
        _ => {}
    }
    h.finish()
}

/// Narrow untracked + structural inputs for `"settings-nav"` so plugin body ticks (such as
/// `plugin:updater` advancing `updater::revision_untracked` or its own surface version) reuse the
/// built navigation rail without rebuilding it.
fn nav_region_inputs(s: &dyn SettingsHost, p: &Pal, width: f32, height: f32, frame: &FrameData) -> u64 {
    use std::hash::{DefaultHasher, Hash, Hasher};

    let mut h = DefaultHasher::new();
    let pages = s.settings_pages();
    (
        (p.theme, p.generation, p.dark, p.forced, p.readable, opencode_ui::readability::stamp()),
        (width.to_bits(), height.to_bits()),
        opencode_i18n::locale().id(),
        opencode_ui::scroller::device_scale().to_bits(),
        (opencode_ui::style::touch_controls(), opencode_ui::style::hover_none()),
        (
            opencode_ui::scroller::gutter("settings-nav-groups") > 0.0,
            opencode_ui::scroller::gutter("settings-results-scroll") > 0.0,
        ),
        s.is_settings_window(),
        &pages.page,
        s.settings().model_roles(),
        pages::devices::link_enabled(s),
        frame.multiple_servers(s),
    )
        .hash(&mut h);
    let plugin_tabs = frame.plugin_pages(s);
    plugin_tabs.len().hash(&mut h);
    for meta in plugin_tabs {
        (&meta.id, &meta.title, meta.in_about_group, meta.in_server_group).hash(&mut h);
        match &meta.icon {
            rune::IconSource::Static(ic) => (0u8, ic.name).hash(&mut h),
            rune::IconSource::Dynamic(ic) => (1u8, ic.view().to_bits(), ic.body()).hash(&mut h),
        }
    }
    let searching = search::active(s);
    searching.hash(&mut h);
    if searching {
        (
            &pages.find.query.text,
            pages.find.query.focused,
            pages.find.highlighted.as_deref(),
            pages.find.selected.as_deref(),
            opencode_ui::keymap::overrides::version(),
            s.commands_catalog_version(),
            s.settings().terminal_leader_key.as_deref(),
        )
            .hash(&mut h);
        for item in frame.plugin_search(s) {
            (&item.owner, &item.page, &item.id, &item.title, &item.description, &item.keywords).hash(&mut h);
        }
        for srv in frame.servers(s) {
            (&srv.key, &srv.name, srv.availability.can_index()).hash(&mut h);
        }
        for proj in s.projects() {
            (&proj.id, &proj.name, &proj.directory).hash(&mut h);
        }
    }
    h.finish()
}

/// `.settings-nav`: Back button, search, then page groups (`navigation.tsx`, `opencode#67970`).
/// A project's pages have Back to projects and their tabs, without the search.
fn nav<H: SettingsHost + PopupHost + 'static>(s: &H, p: &Pal, width: f32, height: f32, frame: &FrameData) -> El {
    let is_project = matches!(s.settings_pages().page, Page::Project(..));
    let show_back = is_project || !s.is_settings_window();
    let header = show_back.then(|| back_button::<H>(p, is_project).mb(28.0));
    if let Page::Project(dir, _) = &s.settings_pages().page {
        let dir = dir.clone();
        let tabs = pages::project::Tab::ALL
            .iter()
            .fold(col().key("settings-nav-group-0").role("tablist").label_static(t!("command.category.settings")).focus_group().w_full().gap(4.0), |c, tab| {
                c.child(nav_item(s, p, &Page::Project(dir.clone(), *tab), frame))
            });
        return col()
            .key("settings-nav")
            .w(width)
            .gap(16.0)
            .children(header)
            .child(col().key("settings-nav-groups").w_full().child(tabs));
    }
    let has_header = header.is_some();
    let nav = col().key("settings-nav").w(width).gap(16.0).children(header);
    let header_h = if has_header { 28.0 + 28.0 + 16.0 } else { 0.0 };
    let room = |gap: f32| if height > 0.0 { (height - 50.0 - 48.0 - header_h - 28.0 - gap).max(120.0) } else { 480.0 };
    let field = col().key("settings-search-list").w_full().child(search::field(s, p, false));
    if search::active(s) {
        let snap = frame.search_snapshot();
        return nav.child(field.child(search::results_with(s, p, &snap).max_h(room(0.0))));
    }
    let nav = nav.child(field);
    let room = room(16.0);
    let groups = groups_with(s, frame.plugin_pages(s));
    let content_h: f32 = groups.iter().map(|g| g.len() as f32 * 28.0 + g.len().saturating_sub(1) as f32 * 4.0).sum::<f32>()
        + groups.len().saturating_sub(1) as f32 * 18.0;
    let gutter = if content_h > room + 0.5 { 8.0 } else { 0.0 };
    let mut list = col().key("settings-nav-list").role("tablist").label_static(t!("command.category.settings")).focus_group().w_full().pr(gutter).gap(18.0);
    for (g, group) in groups.into_iter().enumerate() {
        let items = group.iter().fold(col().key(format!("settings-nav-group-{g}")).w_full().gap(4.0), |c, page| c.child(nav_item(s, p, page, frame)));
        list = list.child(items);
    }
    let groups = opencode_ui::scroller::scroller("settings-nav-groups")
        .build::<H>(p, col().w_full().shrink().min_h(0.0).scroll_fade(rune::ScrollFade::feather(24.0)).scroll_margin(24.0), list);
    nav.child(col().key("settings-nav-room").w_full().max_h(room).child(groups))
}

fn press_nav_item(host: &mut dyn SettingsHost, to: &Page, tx: &mut Tx) {
    if &host.settings_pages().page != to || search::active(host) {
        pages::open_page(host, to.clone(), tx);
    } else {
        tx.live_only();
    }
}

fn drag_nav_item(host: &mut dyn SettingsHost, to: &Page, d: &Drag, tx: &mut Tx) {
    let mouse = tx.button() == PointerButton::Primary && !opencode_ui::style::touch_controls();
    if d.phase == Phase::Down && mouse && (&host.settings_pages().page != to || search::active(host)) {
        pages::open_page(host, to.clone(), tx);
    } else {
        tx.live_only();
    }
}

/// Whether the wide `settings-content` container is mounted with `role("tabpanel")`: suppressed
/// while search is active (including when widening a project page past 800 px with an active query).
fn tabpanel_visible(s: &dyn SettingsHost) -> bool {
    !search::active(s)
}

fn nav_item<H: SettingsHost + 'static>(s: &H, p: &Pal, page: &Page, frame: &FrameData) -> El {
    let on = pages::resolved_page(s).rail_page() == page;
    let controls_panel = on && tabpanel_visible(s);
    let ink = if on { p.text } else { p.muted };
    let label = label_with(s, page, frame);
    let to = page.clone();
    let pressed = page.clone();
    row()
        .key(format!("settings-nav-{}", page.id()))
        .role("tab")
        .label(label.clone())
        .focusable(true)
        .focus_selected(on)
        .controls(if controls_panel {
            "settings-content"
        } else {
            ""
        })
        .w_full()
        .h(28.0)
        .px(6.0)
        // `tabs-v2-trigger`'s gap is 8 (opencode#65998; measured next to official).
        .gap(8.0)
        .center_y()
        .radius(6.0)
        .focus_inset(p)
        .fill(if on { p.layer3 } else { Color::TRANSPARENT })
        // Under the pointer a row that isn't the open page takes `bg-layer-01` and the base ink,
        // over 120 ms (`transition: background-color, color 120ms ease-in-out`).
        .hover(if on { p.layer3 } else { p.layer1 })
        .hover_group()
        .hover_motion(NAV_FADE, NAV_FADE)
        .on_press(move |s: &mut H, tx: &mut Tx| press_nav_item(s, &to, tx))
        .on_drag(move |s: &mut H, d: &mut Drag, tx: &mut Tx| drag_nav_item(s, &pressed, d, tx))
        .child(icon(glyph_with(s, page, frame), 16.0).color(ink).group_color(p.text))
        .child(text(label).font(TAB).color(ink).group_color(p.text).truncate())
}

fn press_back(host: &mut dyn SettingsHost, project: bool, tx: &mut Tx) {
    tx.instant();
    if project {
        pages::open_page(host, Page::Projects, tx);
    } else {
        crate::back_to_app(host, tx);
    }
}

/// `.settings-back`: the arrow and "Back to app" ("Back to projects" on a project's pages).
fn back_button<H: SettingsHost + 'static>(p: &Pal, project: bool) -> El {
    let words = if project { t!("settings.backToProjects") } else { t!("settings.backToApp") };
    row()
        .key("settings-back")
        .role("button")
        .label(words)
        .help(words)
        .help_keys([t!("common.key.esc")])
        .h(28.0)
        .px(6.0)
        .gap(8.0)
        .center_y()
        .radius(6.0)
        .self_start()
        .focus_default(p)
        .hover_group_focus()
        .hover(p.layer1)
        .on_press(move |s: &mut H, tx: &mut Tx| press_back(s, project, tx))
        .child(icon(&ic::ARROW_LEFT, 16.0).mirror_in_rtl().color(p.muted).group_color(p.text))
        .child(text(words).font(BACK).color(p.muted).group_color(p.text))
}

fn build_narrow_menu(s: &dyn SettingsHost) -> Menu {
    let frame = FrameData::default();
    let groups = groups_with(s, frame.plugin_pages(s));
    let selected = s.settings_pages().page.id().to_owned();
    let rows = groups.iter().map(|g| g.len() + 1).sum::<usize>() as f32;
    let mut menu = Menu::new(t!("command.category.settings")).align(rune::Align::End).gap(8.0).rows_before_scroll(rows);
    for (g, group) in groups.iter().enumerate() {
        if g > 0 {
            menu = menu.separator();
        }
        menu = menu.items(group.iter().map(|page| Item::new(page.id(), label_with(s, page, &frame)).icon(glyph_with(s, page, &frame)).checked(page.id() == selected)));
    }
    menu
}

fn pick_narrow_page(host: &mut dyn SettingsHost, picked: Option<&str>, tx: &mut Tx) {
    if let Some(id) = picked {
        pages::open_page(host, Page::parse(id), tx);
    }
}

/// `.settings-mobile-nav`: Back on the bar's start, the open page's menu at its end.
fn narrow_bar<H: SettingsHost + PopupHost + 'static>(s: &H, p: &Pal, inset: f32, frame: &FrameData) -> El {
    let is_project = matches!(s.settings_pages().page, Page::Project(..));
    let show_back = is_project || !s.is_settings_window();
    let current = label_with(s, &s.settings_pages().page, frame);
    let trigger = row()
        .key("settings-mobile-menu")
        .role("button")
        .label(current.clone())
        .h(28.0)
        .px(11.0)
        .gap(6.0)
        .center_y()
        .radius(6.0)
        .fill(p.bg_base)
        .box_shadow(Pal::ring_out(p.ring))
        .focus_default(p)
        .hover(p.hover)
        .press(p.pressed)
        .menu_button("settings-mobile-menu", |s: &mut H, tx: &mut Tx| {
            let menu = build_narrow_menu(s);
            popup::open(s, menu, "settings-mobile-menu", tx, |s: &mut H, picked, tx| pick_narrow_page(s, picked, tx));
        })
        .child(text(current).font(TAB).color(p.text))
        .child(icon(&ic::CHEVRON_DOWN, 16.0).color(p.icon_muted));
    let actions = row()
        .key("settings-mobile-actions")
        .center_y()
        .gap(8.0)
        .child(trigger);
    row()
        .key("settings-mobile-nav")
        .w_full()
        .px(inset)
        .py(8.0)
        .center_y()
        .justify_between()
        .fill(p.bg_base)
        .border_sides([0.0, 0.0, 0.5, 0.0], p.border_muted)
        .border_layout()
        .child(if show_back { back_button::<H>(p, is_project) } else { el() })
        .child(actions)
}
