use std::rc::Rc;

use super::*;
use crate::popup::MenuButton as _;
use crate::popup::{self, Item, Menu};
use opencode_ui::virtual_key::with_stack_key_parts;
use opencode_kit::servers::ServerKey;
use opencode_i18n::t;

// ---------------------------------------------------------------------------------------------
// Home's projects (`home/projects/view.tsx`, `view.css`, `menu.tsx`): the column beside the
// sessions, its rows with their hover actions and menu, and Settings and Help under them; on a
// narrow window the same rows in a dropdown.

/// Add project with one server listed (`onChooseProject(props.servers[0])`): this computer's
/// folder dialog for the app's own server, the server's own folders for another.
fn add_project(s: &mut App, tx: &mut Tx) {
    let key = crate::servers::runtime::active(s).clone();
    super::servers::choose_project(s, &key, tx);
    super::picked(s, tx);
}

/// `HomeProjectsPanel`. Wide: 280 pt, 56 down and sticking there (`lg:sticky lg:top-14 lg:mt-14`),
/// its header 52 below that, on the first group's line (`lg:pt-[52px]`), and Settings and Help
/// under the list; as tall as the page leaves under those 56 (`lg:h-[calc(100cqh-56px)]`, the page
/// `page_h` tall when known), its rows scrolling inside it, so it stays put at any height.
/// Stacked above the sessions: 10 down (`mt-2.5`), Settings and Help at the foot.
pub(super) fn column(s: &App, p: &Pal, selected: Option<&model::Project>, wide: bool, page_h: f32) -> El {
    let used = s.used_projects();
    let server = crate::servers::runtime::active(s);
    let failed = s.kernel.slots.get(&crate::projects::HOME_STATE).servers.iter().any(|v| v.key == *server && v.failed());
    // `h-7 pl-1.5 pr-3`: Projects in muted 530, and, with one server, the large ghost-muted
    // folder-add button (disabled while it's down).
    let mut header = row().key("home-projects-header").w_full().h(28.0).pl(6.0).pr(12.0).center_y().child(text(t!("home.projects")).role("heading").level(2).font(HOME_MED).color(p.muted)).child(spacer());
    if s.kernel.slots.get(&crate::projects::HOME_STATE).servers.len() <= 1 {
        let add = el().key("home-add-project").role("button").label_static(t!("home.project.add")).help(t!("home.project.add")).size(28.0, 28.0).radius(6.0).focus_inset(p).center();
        let add = if failed { add.opacity(0.5).disabled(true).hit().cursor(rune::Cursor::NotAllowed) } else { add.hover(p.hover).press(p.pressed).on_press(|s: &mut App, tx: &mut Tx| add_project(s, tx)) };
        header = header.child(add.child(icon(&ic::FOLDER_ADD_LEFT, 16.0).color(p.icon_muted)));
    }
    // `pr-3`, rows `gap-1`; a row is as wide as the list leaves it, less the scroll bar's gutter
    // while the rows overflow.
    let row_w = PROJECTS_W - 12.0 - if wide { session_view::scroller::gutter("home-projects-scroll") } else { 0.0 };
    let mut rows = col().key("home-projects-list").w_full().pr(12.0).gap(4.0);
    if super::servers::grouped(s) {
        rows = rows.child(super::servers::groups(s, p, false, row_w));
    } else if used.is_empty() {
        // `HomeProjectEmpty`: Add project, disabled (60%) while the server is down (`view.tsx:619`).
        let add = nav_row(p, "home-add-project-empty", &ic::FOLDER_ADD_LEFT, t!("home.project.add")).w_full();
        rows = rows.child(if failed {
            add.opacity(0.6).disabled(true)
        } else {
            add.on_press(|s: &mut App, tx: &mut Tx| add_project(s, tx))
        });
    } else {
        // All projects first, as in the narrow dropdown. Official's column has no such row, so a
        // chosen project could only be cleared by clicking it again, which nothing hints at.
        let mut all = nav_row(p, "hp-all", &ic::FOLDER, t!("home.projects.all")).w(row_w).on_press(|s: &mut App, tx: &mut Tx| {
            s.clear_home_project(tx);
            super::picked(s, tx);
        });
        if selected.is_none() {
            all = all.fill(p.layer3);
        }
        rows = rows.child(all);
        for proj in used {
            let active = selected.is_some_and(|sel| opencode_servers::home::same_directory_key(&sel.directory) == opencode_servers::home::same_directory_key(&proj.directory));
            rows = rows.child(project_row_inner(s, p, server, proj, active, failed, row_w));
        }
    }
    if !wide {
        return col().key("home-projects").w_full().mt(10.0).gap(16.0).child(header).child(rows);
    }
    // `home-projects-viewport`: the rows scroll in what the column leaves them, their edges
    // masked 16 pt while rows hide past them (`index.css:353-376`), with a plain
    // `overflow-y-auto` box's bar (`view.tsx:227`).
    let viewport = col().w_full().shrink().min_h(0.0).scroll_fade(rune::ScrollFade::strength(16.0).linear().full_at(0.01));
    let rows = session_view::scroller::scroller("home-projects-scroll").build::<App>(p, viewport, rows);
    let c = col().key("home-projects").w(PROJECTS_W).gap(16.0).child(header).child(rows);
    let c = if page_h > 56.0 { c.h(page_h - 56.0).self_start() } else { c };
    // `HomeUtilityNav` `mb-8 mt-4`, after the panel's `gap-4`.
    c.mt(56.0).pt(52.0).sticky_top(56.0).child(utility(p, true).mt(16.0).mb(32.0))
}

/// `HomeUtilityNav`: Automations, Settings and Help. Under the projects (`lg:flex-col lg:pr-3`, full-width
/// rows `gap-1`), or along Home's foot, one at each end.
pub(super) fn utility(p: &Pal, stacked: bool) -> El {
    let automations = nav_row(p, "home-automations", &crate::automations::CLOCK, t!("automations.title"))
        .on_press(|s: &mut App, tx: &mut Tx| crate::automations::open(s, tx));
    let settings = nav_row(p, "home-settings", &ic::SETTINGS_GEAR, t!("sidebar.settings")).on_press(|s: &mut App, tx: &mut Tx| {
        if !s.settings_open() {
            s.toggle_settings(tx);
        }
    });
    let help = nav_row(p, "home-help", &ic::HELP, t!("sidebar.help")).on_press(|_: &mut App, tx: &mut Tx| {
        crate::open_in::open_external(tx, "https://opencode.ai/desktop-feedback");
    });
    if stacked {
        return col()
            .key("home-utility")
            .w_full()
            .pr(12.0)
            .gap(4.0)
            .child(automations.w_full())
            .child(settings.w_full())
            .child(help.w_full());
    }
    // `[&>button]:w-auto`: each as wide as its icon and label.
    row().w_full().gap(4.0).justify_between().child(automations).child(settings).child(help)
}

/// `HomeProjectNavButton`: 28 tall, `px-1.5 gap-2`, the normal (16 pt) icon in icon-muted, the
/// label muted at 440 going to the text colour over the layer-01 hover.
fn nav_row(p: &Pal, key: &str, glyph: &'static Icon, label: &str) -> El {
    row()
        .key(key)
        .role("button")
        .label(label)
        .h(28.0)
        .px(6.0)
        .gap(8.0)
        .center_y()
        .radius(6.0)
        .focus_inset(p)
        .hover_group()
        .hover(p.layer1)
        .child(icon(glyph, 16.0).key("icon").color(p.icon_muted))
        // `text-left` on a `flex-1` label: at the left edge right to left too.
        .child(text(label).font(HOME).color(p.muted).group_color(p.text).grow(1.0).shrink().truncate().align(text_left()))
}

/// The project menu's trigger: scoped by server and directory so identical project IDs across
/// servers (or multiple `"global"` folders) never share a popup anchor.
fn menu_key(server: &ServerKey, id: &str, dir: &str) -> String {
    format!("hp-menu-{server}-{id}-{dir}")
}

/// `HomeProjectRow` in a column `width` wide: the avatar and name as the nav button (layer-01
/// hovered, layer-03 selected), and at its end, while hovered or its menu is open, More options
/// and New session (small ghost-muted IconButtons, `right-1 gap-1 pl-2`) over an 8 pt fade into
/// the row's surface. A click scopes Home to it; a right-click opens its menu.
pub(super) fn project_row(s: &App, p: &Pal, server: &ServerKey, proj: &model::Project, active: bool, width: f32) -> El {
    let failed = s.kernel.slots.get(&crate::projects::HOME_STATE).servers.iter().any(|v| v.key == *server && v.failed());
    project_row_inner(s, p, server, proj, active, failed, width)
}

fn project_row_inner(s: &App, p: &Pal, server: &ServerKey, proj: &model::Project, active: bool, failed: bool, width: f32) -> El {
    let menu_open = s.popup.is_open()
        && with_stack_key_parts(&["hp-menu-", server.as_str(), "-", proj.id.as_str(), "-", proj.directory.as_str()], |menu| s.popup.open_at(menu));
    let hover_none = session_view::style::hover_none();
    let _ = &*s.appearance_state.icons;
    let icons_ver = (
        rune::Tracked::id(&s.appearance_state.icons),
        rune::Tracked::version(&s.appearance_state.icons),
    );
    let row_ver = {
        use std::hash::{DefaultHasher, Hash, Hasher};
        let mut h = DefaultHasher::new();
        (
            (p.theme, p.generation, p.dark, p.forced, p.readable, opencode_ui::readability::stamp()),
            opencode_i18n::locale().id(),
            session_view::scroller::device_scale().to_bits(),
            hover_none,
            icons_ver,
            (
                server.as_str(),
                proj.id.as_str(),
                proj.name.as_str(),
                proj.directory.as_str(),
                proj.icon.source(&proj.id),
                proj.icon.color.as_str(),
            ),
            (active, menu_open, failed, width.to_bits()),
        )
            .hash(&mut h);
        h.finish()
    };
    with_stack_key_parts(&["hp-", server.as_str(), "-", proj.id.as_str(), "-", proj.directory.as_str()], |row_key| {
        rune::memo(row_key, row_ver, || {
            let menu = menu_key(server, &proj.id, &proj.directory);
            let id: Rc<str> = Rc::from(proj.id.as_str());
            let dir: Rc<str> = Rc::from(proj.directory.as_str());
            let (menu_id, ctx_id) = (Rc::clone(&id), id);
            let (menu_dir, ctx_dir, new_dir) = (Rc::clone(&dir), Rc::clone(&dir), Rc::clone(&dir));
            let (menu_server, ctx_server, new_server, click_server) = (server.clone(), server.clone(), server.clone(), server.clone());
            let surface = if active { p.layer3 } else { p.layer1 };
            // `pl-2`, two 20 pt buttons `gap-1`: the fade runs over the first 8.
            let actions_w = 8.0 + 20.0 + 4.0 + 20.0;
            let actions = row()
                .key("actions")
                // 2 clear of the row's top and bottom, where the row's inset focus ring runs.
                .pin(None, Some(2.0), Some(4.0), Some(2.0))
                .w(actions_w)
                .pl(8.0)
                .gap(4.0)
                .center_y()
                .linear_gradient(std::f32::consts::FRAC_PI_2, [(0.0, surface.alpha(0.0)), (8.0 / actions_w, surface), (1.0, surface)])
                .child(
                    icon_button(p, &menu, &format!("{}: {}", t!("common.moreOptions"), proj.name), &ic::OUTLINE_DOTS, Some(menu_open))
                        .menu_button(menu, move |s: &mut App, tx: &mut Tx| open_menu(s, &menu_server, &menu_id, &menu_dir, tx)),
                )
                .child(icon_button(p, &format!("hp-new-{new_server}-{}-{}", proj.id, proj.directory), &format!("{}: {}", t!("command.session.new"), proj.name), &ic::EDIT, None).on_press(move |s: &mut App, tx: &mut Tx| {
                    crate::servers::runtime::switch(s, &new_server);
                    s.new_session_in(&new_dir, tx);
                }));
            // The nav button: hovered itself, its label goes to the text colour; the pointer on the
            // actions leaves it muted while the row keeps its hover surface. Unreachable servers dim and
            // disable selection (`home/projects/view.tsx`: `disabled={serverUnreachable()}` `disabled:opacity-60`).
            let nav = row()
                .key("nav")
                .role("button")
                .label(proj.name.as_str())
                .grow(1.0)
                .shrink()
                .min_w(0.0)
                .h(28.0)
                .px(6.0)
                .gap(8.0)
                .center_y()
                .radius(6.0)
                .focus_inset(p)
                .hover_group()
                .child(crate::icons::badge(s, p, Some(proj), &proj.name))
                .child(text(proj.name.as_str()).key("label").font(HOME).color(if active { p.text } else { p.muted }).group_color(p.text).grow(1.0).shrink().truncate().align(text_left()));
            let nav = if failed {
                nav.opacity(0.6).disabled(true)
            } else {
                nav.on_press(move |s: &mut App, tx: &mut Tx| {
                    tx.instant();
                    crate::projects::home::toggle(s, &click_server, &dir);
                    s.project_state.home_menu_open = false;
                    super::picked(s, tx);
                })
            };
            let mut r = row()
                .key(row_key)
                .w(width)
                .h(28.0)
                .center_y()
                .radius(6.0)
                .hover_group()
                .hover(surface)
                .on_secondary_press(move |s: &mut App, _: rune::PointerPress, tx: &mut Tx| open_menu(s, &ctx_server, &ctx_id, &ctx_dir, tx))
                .child(nav)
                .child(if menu_open || hover_none { actions } else { actions.group_opacity(0.0, 1.0) });
            if active || menu_open {
                r = r.fill(surface);
            }
            r
        })
    })
}

/// A small ghost-muted IconButton: 20 pt, `rounded-[4px]`, the 16 pt icon in icon-muted, the
/// overlay hovered and the pressed overlay (with icon-base) pressed or while its menu is open.
pub(crate) fn icon_button(p: &Pal, key: &str, label: &str, glyph: &'static Icon, expanded: Option<bool>) -> El {
    let open = expanded == Some(true);
    let mut b = el()
        .key(key)
        .role("button")
        .label(label)
        .size(20.0, 20.0)
        .radius(4.0)
        .center()
        .child(icon(glyph, 16.0).color(if open { p.icon } else { p.icon_muted }));
    if let Some(exp) = expanded { b = b.expanded(exp); }
    if open { b.fill(p.pressed) } else { b.hover(p.hover).press(p.pressed) }
}

/// `ProjectMenuItems`: New session, Import session, Edit project, Reveal in File Explorer (a
/// local server's), Clear notifications (while any of its sessions is unread), then Close.
/// Server `server`'s project `id`: the menu reads it there, and its picks act there.
fn open_menu(s: &mut App, server: &ServerKey, id: &str, dir: &str, tx: &mut Tx) {
    crate::servers::runtime::with_server(s, server, |s| open_project_menu_in(s, id, Some(dir), menu_key(server, id, dir), tx));
}

fn find_project<'a>(s: &'a App, id: &str, dir: Option<&str>) -> Option<&'a model::Project> {
    dir.and_then(|d| {
        let key = opencode_servers::home::same_directory_key(d);
        s.projects.iter().find(|p| p.id == id && opencode_servers::home::same_directory_key(&p.directory) == key)
    })
    .or_else(|| s.project(id))
}

fn open_project_menu_in(s: &mut App, id: &str, dir: Option<&str>, anchor: String, tx: &mut Tx) {
    let Some(proj) = find_project(s, id, dir).cloned() else { return };
    let server = crate::servers::runtime::active(s).clone();
    let unread = project_unread(s, &proj).next().is_some();
    let local = matches!(&*s.source, crate::Source::Live { server, .. } if server.is_local());
    // `ProjectMenuItems` (`home/projects/menu.tsx:28-64`): New session, View history (when
    // project navigation is on), Import session, Edit project, Reveal in ..., Clear notifications,
    // separator, Close.
    let mut menu = Menu::new(t!("command.category.project"))
        .min_width(160.0)
        .align(Align::End)
        .gap(6.0)
        .item(Item::new("new-session", t!("command.session.new")));
    menu = menu
        .item(Item::new("import", t!("command.session.import")).enabled(!s.project_state.import.importing()))
        .item(Item::new("edit", t!("dialog.project.edit.title")));
    if local {
        menu = menu.item(Item::new("reveal", super::super::location_card::reveal_label()));
    }
    menu = menu.item(Item::new("clear", t!("sidebar.project.clearNotifications")).enabled(unread)).separator().item(Item::new("close", t!("common.close")));
    popup::open_drawn(s, menu, anchor, tx, move |s: &mut App, picked, tx| {
        // New session and Edit project target the project's server directly; the rest act on it
        // from here.
        if picked == Some("edit") {
            let Some(dir) = crate::servers::runtime::with_server_no_snap(s, &server, |s| {
                find_project(s, &proj.id, Some(&proj.directory)).map(|p| p.directory.clone())
            })
            .flatten() else {
                return;
            };
            if server != *crate::servers::runtime::active(s) {
                crate::servers::runtime::switch(s, &server);
            }
            tx.instant();
            crate::settings::open_settings_on_server(
                s,
                server,
                crate::settings::pages::Page::Project(dir, crate::settings::pages::project::Tab::General),
                tx,
            );
            return;
        }
        if picked == Some("new-session") {
            crate::servers::runtime::switch(s, &server);
        }
        crate::servers::runtime::with_server(s, &server, |s| match picked {
            Some("new-session") => s.new_session_in(&proj.directory, tx),
            Some("import") => s.import_session(&proj.directory, tx),
            Some("history") => super::browse::history(s, &server, &proj, tx),
            Some("reveal") => super::super::location_card::reveal_project(s, &proj),
            Some("clear") => s.clear_project_notifications(&proj, tx),
            Some("close") => {
                let server = crate::servers::runtime::active(s).clone();
                s.close_project(&server, &proj.id, tx);
            }
            _ => {}
        });
    });
}

/// `proj`'s unread root sessions among those this window has loaded, in its folder
/// (`notification.project.hasUnread`: the data store's sessions, not Home's index).
fn project_unread<'a>(s: &'a App, proj: &'a model::Project) -> impl Iterator<Item = &'a SessionInfo> + 'a {
    let dir = crate::projects::clean_dir(&proj.directory);
    s.sessions.iter().filter(move |i| {
        i.parent.is_none() && !i.is_archived() && (i.unread() || crate::session_menu::unread::manual(s, crate::servers::runtime::active(s), &i.id)) && crate::projects::clean_dir(&i.directory) == dir
    })
}

impl App {
    /// A project's New session: a draft in its folder (`openProjectNewSession`).
    pub(crate) fn new_session_in(&mut self, dir: &str, tx: &mut Tx) {
        self.close_settings();
        self.project_state.home_menu_open = false;
        *self.default_dir = dir.to_owned();
        self.new_draft_tab(tx);
        tx.settle();
    }

    /// Whether any of `proj`'s sessions is unread (`notification.project.hasUnread`).
    pub(crate) fn project_has_unread(&self, proj: &model::Project) -> bool {
        project_unread(self, proj).next().is_some()
    }

    /// Clear notifications: its sessions read, here and on the server.
    pub(crate) fn clear_project_notifications(&mut self, proj: &model::Project, tx: &mut Tx) {
        let ids: Vec<String> = project_unread(self, proj).map(|i| i.id.to_string()).collect();
        tx.instant();
        for id in ids {
            crate::session_menu::unread::read(self, &id);
        }
    }
}

/// The focused server's name, when the picker names it in place of "All projects": under
/// Consolidated, with several servers and no project chosen (`scopedServer`, opencode#66265).
fn scoped_server<'a>(s: &'a App, selected: Option<&model::Project>) -> Option<&'a str> {
    if selected.is_some() || !s.settings.home_search() {
        return None;
    }
    let servers = &s.kernel.slots.get(&crate::projects::HOME_STATE).servers;
    let key = crate::projects::home::server(s);
    (servers.len() > 1).then(|| servers.iter().find(|v| v.key == key).map(|v| v.label.as_str())).flatten()
}

/// The picker's label (`label()`): the chosen project, else the scoped server, else All projects.
fn picker_label<'a>(selected: Option<&'a model::Project>, scoped: Option<&'a str>) -> &'a str {
    selected.map(|proj| proj.name.as_str()).or(scoped).unwrap_or(t!("home.projects.all"))
}

/// The narrow window's projects dropdown (`home-projects-dropdown`): 40 tall and full width,
/// `px-1.5 gap-2`, bg-base going to layer-01 hovered; the selected project's avatar (a small
/// folder for all of them), its name, and a small chevron in icon-muted.
pub(super) fn dropdown_trigger(s: &App, p: &Pal, selected: Option<&model::Project>) -> El {
    let open = s.project_state.home_menu_open;
    let scoped = scoped_server(s, selected);
    let lead = match selected {
        Some(proj) => crate::icons::badge(s, p, Some(proj), &proj.name),
        None => icon(if scoped.is_some() { &ic::SERVER } else { &ic::FOLDER }, 16.0).color(p.text),
    };
    let label = picker_label(selected, scoped);
    // With several servers, the focused one's name under it, muted at 70%
    // (`leading-[var(--line-height-compact)]`); not when the first line already names it.
    let name = text(label).key("name").font(UI).color(p.text).truncate().dir(rune::Direction::Auto);
    let server = (scoped.is_none() && s.kernel.slots.get(&crate::projects::HOME_STATE).servers.len() > 1).then(|| {
        let key = crate::projects::home::server(s);
        s.kernel.slots.get(&crate::projects::HOME_STATE).servers.iter().find(|v| v.key == key).map(|v| text(v.label.as_str()).key("server").font(UI).color(p.muted).opacity(0.7).truncate().dir(rune::Direction::Auto))
    });
    let labels = col().key("labels").grow(1.0).shrink().min_w(0.0).child(name).children(server.flatten());
    row()
        .key("home-projects-trigger")
        .role("button")
        .label_static(t!("home.projects"))
        .expanded(open)
        .w_full()
        .h(40.0)
        .px(6.0)
        .gap(8.0)
        .center_y()
        .radius(6.0)
        .focus_inset(p)
        .fill(if open { p.layer1 } else { p.bg_base })
        .hover(p.layer1)
        .on_layout_tx(|s: &mut App, r: [f32; 4], tx: &mut Tx| {
            if (s.project_state.trigger_w - r[2]).abs() > 0.5 {
                s.project_state.trigger_w = r[2];
            } else {
                tx.live_only();
            }
        })
        .on_press(|s: &mut App, tx: &mut Tx| {
            tx.instant();
            s.project_state.home_menu_open = !s.project_state.home_menu_open;
        })
        .child(lead)
        .child(labels)
        .child(icon(&ic::CHEVRON_DOWN, 16.0).color(p.icon_muted))
}

/// Consolidated navigation's compact project picker at the end of Home's search field
/// (`HomeProjectsView`'s `scope`, `home-project-scope`): includes selected project in accessible
/// label and exposes `aria-expanded`.
pub(super) fn scope_trigger(s: &App, p: &Pal, selected: Option<&model::Project>) -> El {
    let open = s.project_state.home_menu_open;
    let scoped = scoped_server(s, selected);
    let label = picker_label(selected, scoped);
    let lead = match selected {
        Some(proj) => Some(crate::icons::badge(s, p, Some(proj), &proj.name)),
        None => scoped.is_some().then(|| icon(&ic::SERVER, 16.0).color(p.icon_muted)),
    };
    row()
        .key("home-projects-trigger")
        .role("button")
        .label(format!("{}: {label}", t!("home.projects")))
        .expanded(open)
        .h(28.0)
        .max_w(220.0)
        .shrink()
        .min_w(0.0)
        .mr(-4.0)
        .pl(8.0)
        .pr(6.0)
        .gap(6.0)
        .center_y()
        .radius(4.0)
        .preserve_focus_on_press(true)
        .focus_inset(p)
        .fill(if open { p.pressed } else { rune::Color::TRANSPARENT })
        .hover(if open { rune::Color::TRANSPARENT } else { p.hover })
        .hover_group()
        .on_press(|s: &mut App, tx: &mut Tx| {
            tx.instant();
            s.project_state.home_menu_open = !s.project_state.home_menu_open;
        })
        .children(lead)
        .child(text(label).key("name").font(UI).color(if open { p.text } else { p.muted }).group_color(p.text).truncate().dir(rune::Direction::Auto))
        .child(icon(&ic::CHEVRON_DOWN, 16.0).color(p.icon_muted))
}

/// The dropdown's popover: as wide as its trigger and 6 below it, `rounded-[10px] bg-base p-1.5`,
/// the floating elevation; All projects, the project rows, then Add project.
pub(crate) fn home_projects_popover(s: &App, p: &Pal) -> Option<[El; 2]> {
    if s.route != Route::Home || !s.project_state.home_menu_open {
        return None;
    }
    let selected_dir = s.home_selected().map(|p| opencode_servers::home::same_directory_key(&p.directory));
    let scope = super::scoped();
    let width = if scope { 280.0 } else { s.project_state.trigger_w.max(160.0) };
    let server = crate::servers::runtime::active(s);
    let failed = s.kernel.slots.get(&crate::projects::HOME_STATE).servers.iter().any(|v| v.key == *server && v.failed());
    // The same `home-projects-viewport` as the column's, its bar too.
    let viewport = col().w_full().max_h(320.0).scroll_fade(rune::ScrollFade::strength(16.0).linear().full_at(1.0));
    let scroll = |viewport: El, rows: El| session_view::scroller::scroller("home-projects-menu-scroll").build::<App>(p, viewport, rows);
    let row_w = width - 12.0 - session_view::scroller::gutter("home-projects-menu-scroll");
    // Grouped by server, the rows are the whole panel (`view.tsx:236-325`): no All projects, no
    // Add project row.
    let (all, body, add) = if super::servers::grouped(s) {
        // `max-h-[min(60dvh,…)]`: the whole panel is the list.
        let window_h = rune::memo::layout_with("window", |r| r[3]).unwrap_or(800.0);
        (None, scroll(viewport.max_h(0.6 * window_h - 12.0), super::servers::groups(s, p, true, row_w)), None)
    } else {
        let mut all = nav_row(p, "hpm-all", &ic::FOLDER, t!("home.projects.all")).w_full().mb(4.0).on_press(|s: &mut App, tx: &mut Tx| {
            s.clear_home_project(tx);
            super::picked(s, tx);
        });
        if selected_dir.is_none() {
            all = all.fill(p.layer3);
        }
        let mut list = col().key("home-projects-options").w_full().gap(4.0);
        for proj in s.used_projects() {
            let active = selected_dir.as_deref() == Some(opencode_servers::home::same_directory_key(&proj.directory).as_str());
            list = list.child(project_row_inner(s, p, server, proj, active, failed, row_w));
        }
        let add = nav_row(p, "hpm-add", &ic::FOLDER_ADD_LEFT, t!("home.project.add")).w_full().mt(4.0);
        let add = if failed {
            add.opacity(0.6).disabled(true)
        } else {
            add.on_press(|s: &mut App, tx: &mut Tx| add_project(s, tx))
        };
        (Some(all), scroll(viewport, list), Some(add))
    };
    let menu = col()
        .key("home-projects-popover")
        .role("menu")
        .label_static(t!("home.projects"))
        .anchored("home-projects-trigger", Side::Bottom, if scope { Align::End } else { Align::Start }, if scope { 8.0 } else { 6.0 })
        .w(width)
        .padding(6.0)
        .radius(10.0)
        .fill(p.bg_base)
        .elevate(p.floating)
        .transition(rune::Transition::none())
        .motion(Spring::NONE)
        .on_press(|_: &mut App| {})
        .children(all)
        .child(body)
        .children(add);
    let dismiss = el().key("home-projects-dismiss").a11y_hidden().absolute(0.0, 0.0).w_full().h_full().on_press(|s: &mut App, tx: &mut Tx| {
        tx.instant();
        s.project_state.home_menu_open = false;
    });
    Some([dismiss, menu])
}
