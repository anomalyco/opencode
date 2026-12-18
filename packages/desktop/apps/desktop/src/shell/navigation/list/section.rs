use std::rc::Rc;

use opencode_i18n::{plural, t};
use opencode_kit::model::SharedStr;
use opencode_kit::servers::ServerKey;
use opencode_ui::focus::FocusExt;
use opencode_ui::palette::Pal;
use opencode_ui::popup::{self, Item, Menu};
use rune::{Direction, El, Tx, el, icon, row, spacer, text};
use rune_theme_opencode::icons as ic;

use super::super::view_model::{DateSection, HiddenMark, Section, SectionHeading, SectionKind, StatusBucket};
use super::super::{groups, state_mut};
use super::SECTION_HEAD;
use crate::App;

fn section_title(heading: &SectionHeading) -> String {
    match heading {
        SectionHeading::Status(StatusBucket::NeedsYou) => t!("rune.navigation.section.needsYou").to_owned(),
        SectionHeading::Status(StatusBucket::Running) => t!("navigation.section.running").to_owned(),
        SectionHeading::Status(StatusBucket::Idle) => t!("rune.navigation.section.idle").to_owned(),
        SectionHeading::Date(date) => date_title(*date).to_owned(),
        SectionHeading::Project { directory, .. } if directory.is_empty() => t!("navigation.section.noProject").to_owned(),
        SectionHeading::Project { directory, .. } => opencode_kit::path::basename(directory).to_owned(),
        SectionHeading::Server { name } => name.clone(),
        SectionHeading::Group(g) => g.name.clone(),
        SectionHeading::Running => t!("navigation.section.running").to_owned(),
        SectionHeading::Archived => t!("navigation.section.archived").to_owned(),
    }
}

fn date_title(date: DateSection) -> &'static str {
    match date {
        DateSection::Today => t!("navigation.section.date.today"),
        DateSection::Yesterday => t!("navigation.section.date.yesterday"),
        DateSection::Week => t!("navigation.section.date.week"),
        DateSection::LastWeek => t!("navigation.section.date.lastWeek"),
        DateSection::Month => t!("navigation.section.date.month"),
        DateSection::Older => t!("navigation.section.date.older"),
    }
}

pub(super) fn render_section_header(s: &App, p: &Pal, sec: &Section) -> El {
    let hdr_key = format!("nav-sec-hdr-{}", sec.id);
    let Some(heading) = &sec.heading else {
        return el().key(hdr_key).w_full();
    };
    if let SectionHeading::Group(g) = heading
        && let Some(field) = groups::editing(s, &g.id)
    {
        return row()
            .key(hdr_key)
            .w_full()
            .h(24.0)
            .px(8.0)
            .gap(4.0)
            .center_y()
            .radius(4.0)
            .child(crate::view::sidebar::pinned_area::group_square(g.color, p.dark))
            .child(groups::rename_field(p, field, SECTION_HEAD));
    }
    let proj = match heading {
        SectionHeading::Project { server, project_id: Some(pid), .. } => {
            if server == crate::servers::runtime::active(s) {
                s.project(pid).cloned()
            } else {
                s.checkout.parked_project(server, pid)
            }
        }
        _ => None,
    };
    let icons_ver = matches!(heading, SectionHeading::Project { .. }).then(|| {
        let _ = &*s.appearance_state.icons;
        (rune::Tracked::id(&s.appearance_state.icons), rune::Tracked::version(&s.appearance_state.icons))
    });
    let has_marks = !sec.unread.is_empty() || !sec.read.is_empty();
    let projectless = matches!(heading, SectionHeading::Project { directory, server, .. }
        if directory.is_empty() && server == crate::servers::runtime::active(s)) && crate::start_location::no_project(s);
    let has_context = projectless || matches!(heading, SectionHeading::Group(_) | SectionHeading::Project { project_id: Some(_), .. }) || has_marks;
    let menu_server = has_context.then(|| match heading {
        SectionHeading::Project { server, .. } => server.clone(),
        _ => crate::servers::runtime::active(s).clone(),
    });
    let hidden_draft = sec.collapsed
        && sec.hidden_sessions.iter().any(|(srv, id)| crate::view::sidebar::pins::session_has_draft(s, srv, id, false));
    let hdr_ver = {
        use std::hash::{DefaultHasher, Hash, Hasher};
        let mut h = DefaultHasher::new();
        let proj_key = proj.as_ref().map(|pr| {
            (pr.id.as_str(), pr.name.as_str(), pr.directory.as_str(), pr.icon.source(&pr.id), pr.icon.color.as_str())
        });
        (
            (p.theme, p.generation, p.dark, p.forced, p.readable, opencode_ui::readability::stamp()),
            opencode_i18n::locale().id(),
            opencode_ui::scroller::device_scale().to_bits(),
            icons_ver,
            (sec.id.as_str(), sec.collapsible, sec.collapsed, sec.running, sec.hidden_mark.map(|m| m as u8), hidden_draft),
            (sec.hidden_sessions.len(), sec.rows.len()),
            (proj_key, projectless),
            session_view::style::hover_none(),
            menu_server.as_ref().map(ServerKey::as_str),
        )
            .hash(&mut h);
        match heading {
            SectionHeading::Status(b) => (1u8, *b as u8).hash(&mut h),
            SectionHeading::Project { server, project_id, directory, shelf } => (
                2u8,
                server.as_str(),
                project_id.as_deref(),
                directory.as_str(),
                shelf.as_ref().map(|l| (&*l.first_uid, l.count)),
            )
                .hash(&mut h),
            SectionHeading::Server { name } => (3u8, name.as_str()).hash(&mut h),
            SectionHeading::Group(g) => (4u8, g.id.as_str(), g.name.as_str(), g.color).hash(&mut h),
            SectionHeading::Running => 5u8.hash(&mut h),
            SectionHeading::Archived => 6u8.hash(&mut h),
            SectionHeading::Date(d) => (7u8, d.id()).hash(&mut h),
        }
        sec.unread.len().hash(&mut h);
        for (srv, id) in sec.unread.iter() {
            (srv.as_str(), id.as_str()).hash(&mut h);
        }
        sec.read.len().hash(&mut h);
        for (srv, id) in sec.read.iter() {
            (srv.as_str(), id.as_str()).hash(&mut h);
        }
        h.finish()
    };
    rune::memo(hdr_key.as_str(), hdr_ver, || {
        let title = proj.as_ref().filter(|pr| !pr.name.is_empty()).map_or_else(|| section_title(heading), |pr| pr.name.clone());
        let sec_id = sec.id.clone();
        // Match `packages/app/src/shell/navigation/list.tsx` (`SectionView` `leading`): 10x10 group
        // square (`GroupSquare`), project avatar, or server icon, followed by title and chevron.
        let leading = match heading {
            SectionHeading::Group(g) => Some(crate::view::sidebar::pinned_area::group_square(g.color, p.dark)),
            SectionHeading::Project { directory, .. } if !directory.is_empty() => {
                let mut project = proj.as_ref().map(project_icon::Project::from)
                    .unwrap_or_else(|| project_icon::Project::named(&title));
                if project.color.is_empty() {
                    // Keep the fallback stable across reordering and distinguish same-name checkouts.
                    const COLORS: [&str; 8] = ["orange", "yellow", "cyan", "green", "red", "pink", "blue", "purple"];
                    let hash = sec.id.bytes().fold(0u32, |h, b| h.wrapping_mul(31).wrapping_add(u32::from(b)));
                    project.color = COLORS[hash as usize % COLORS.len()];
                }
                let badge = s.appearance_state.icons.view(&crate::icons::palette(p), project, 16.0);
                Some(el().key("avatar").size(16.0, 16.0).center().child(badge))
            }
            SectionHeading::Project { .. } => {
                Some(el().key("no-project-icon").size(16.0, 16.0).center().child(icon(&ic::FOLDER, 14.0).color(p.icon_muted)))
            }
            SectionHeading::Server { .. } => Some(el().key("server-icon").size(16.0, 16.0).center().child(icon(&ic::SERVER, 12.0).color(p.icon_muted))),
            _ => None,
        };
        let tray = matches!(heading, SectionHeading::Running);
        let tray_label = (tray && sec.collapsed && sec.running > 0).then(|| plural!("navigation.running", sec.running));
        let label = tray_label.clone().unwrap_or(title);
        let has_leading = leading.is_some();
        let hidden_mark = (!tray).then_some(sec.hidden_mark).flatten().map(|m| match m {
            HiddenMark::Attention => el().size(7.0, 7.0).radius(3.5).fill(p.v1_icon_warning),
            HiddenMark::Unread => el().size(7.0, 7.0).radius(3.5).fill(p.bg_accent),
            HiddenMark::Working => session_view::style::activity_ring_sized(p, 12.0),
        });
        // Classic Electron sidebar headings (SectionHeader / GroupHeader) are medium weight in text-muted.
        let color = if sec.kind == SectionKind::ProjectServer { p.text } else { p.muted };
        let title_el = text(label.clone()).font(SECTION_HEAD).color(color).shrink().min_w(0.0).dir(Direction::Auto).truncate();
        // A collapsed section shows how many sessions it holds, centred in a 24 pt box
        // so it lines up under the Sessions bar's options button.
        let collapsed_count = (sec.collapsible && sec.collapsed && !matches!(heading, SectionHeading::Project { shelf: Some(_), .. })).then(|| {
            el().key("count").w(24.0).center().child(
                // Classic group counts render in text-faint with normal weight (GroupHeader count).
                text((sec.hidden_sessions.len() + sec.rows.len()).to_string()).font(crate::view::UI).color(p.faint),
            )
        });
        let title_el = if has_leading { title_el.ml(4.0) } else { title_el };
        let trailing = match heading {
            SectionHeading::Project { directory, server, .. } if !directory.is_empty() => {
                let server = server.clone();
                let dir = directory.clone();
                let label = t!("command.session.new");
                let button = el().key(format!("nav-project-new-{}", sec.id))
                    .role("button").label_static(label).help(label)
                    .size(20.0, 20.0).radius(4.0).center()
                    .focusable(true).focus_inset(p).hover(p.layer2).press(p.pressed)
                    .on_press(move |s: &mut App, tx: &mut Tx| {
                        crate::servers::runtime::switch(s, &server);
                        s.new_session_in(&dir, tx);
                    })
                    .child(icon(&ic::EDIT, 14.0).color(p.icon_muted));
                let slot = el().key("project-action").size(24.0, 20.0).center();
                Some(if session_view::style::hover_none() {
                    slot.child(button)
                } else {
                    slot.children(collapsed_count.map(|count| count.group_opacity(1.0, 0.0).group_focus_within("project-action")))
                        .child(button.pin(Some(2.0), Some(0.0), None, None).group_opacity(0.0, 1.0).group_focus_within("project-action"))
                })
            }
            _ => collapsed_count,
        };
        let mut hdr = row()
            .key(hdr_key.clone())
            .label(label.clone())
            .w_full()
            .h(24.0)
            .px(8.0)
            .gap(4.0)
            .center_y()
            .radius(4.0);
        if let SectionHeading::Project { directory, .. } = heading && !directory.is_empty() {
            hdr = hdr.hover_group().help(directory.clone());
        }
        // A header that can't fold (Group by Date's Today) is only its name (`SectionHeader`'s
        // fallback, `list.tsx`, `opencode#69418`).
        if sec.collapsible {
            hdr = hdr.role("button").hover(p.hover).focus_inset(p);
        }
        if let SectionHeading::Project { shelf: Some(link), .. } = heading {
            let running = plural!("navigation.running", link.count);
            let target = format!("nav-row-{}", link.first_uid);
            hdr = hdr
                .label(format!("{label}, {running}"))
                .on_press(move |s: &mut App, tx: &mut Tx| {
                    tx.instant();
                    state_mut(s).collapsed.remove("working");
                    tx.scroll_into_view_in(super::SHELF_SCROLL_KEY, target.clone());
                    tx.focus_when_shown(target.clone(), true);
                })
                .children(leading)
                .child(title_el)
                .child(spacer())
                .child(text(running).font(SECTION_HEAD).color(p.faint))
                .children(trailing)
                .child(icon(&ic::ARROW_DOWN_TO_LINE, 12.0).color(p.icon_muted));
        } else {
            if sec.collapsible {
                hdr = hdr.expanded(!sec.collapsed).on_press(move |s: &mut App, tx: &mut Tx| {
                    let c = &mut state_mut(s).collapsed;
                    if !c.remove(&sec_id) {
                        c.insert(sec_id.clone());
                    }
                    if groups::project_section(&sec_id) {
                        tx.animated();
                        tx.motion(crate::panels::view::SIDE_SPRING);
                        tx.keep_on_screen(format!("nav-sec-hdr-{sec_id}"));
                        groups::save_collapsed_projects(s);
                    }
                });
            }
            if hidden_draft {
                hdr = hdr.description_static(t!("rune.sidebar.unsentDraft"));
            }
            hdr = if tray {
                hdr
                    .child(title_el)
                    .children(tray_label.is_some().then(|| session_view::style::activity_ring_sized(p, 12.0).ml(4.0)))
                    .child(spacer())
                    .children(hidden_draft.then(|| crate::view::sidebar::pins::draft_mark(p)))
            } else {
                hdr
                    .children(leading)
                    .child(title_el)
                    .child(spacer())
                    .children(hidden_draft.then(|| crate::view::sidebar::pins::draft_mark(p)))
                    .children(hidden_mark)
                    .children(trailing)
                    .children(groups::project_section(&sec.id).then(|| {
                        icon(&ic::CHEVRON_DOWN, 12.0)
                            .key("fold-chevron")
                            .color(p.icon_muted)
                            .motion(crate::panels::view::SIDE_SPRING)
                            .icon_rotation(if sec.collapsed { -std::f32::consts::FRAC_PI_2 } else { 0.0 })
                            .mirror_in_rtl()
                    }))
            };
        }
        let group_id = if let SectionHeading::Group(g) = heading { Some(g.id.clone()) } else { None };
        let project_id = match heading {
            SectionHeading::Project { project_id: Some(pid), .. } => Some(pid.clone()),
            _ => None,
        };
        if let Some(rename_id) = group_id.clone() {
            hdr = hdr.on_double_press(move |s: &mut App, tx: &mut Tx| {
                groups::start_rename(s, &rename_id, tx);
            });
        }
        if let Some(server) = menu_server {
            let unread = Rc::clone(&sec.unread);
            let read = Rc::clone(&sec.read);
            hdr = hdr.on_secondary_press(move |s: &mut App, press, tx| {
                let mut has_base = false;
                let mut menu = if let Some(gid) = &group_id {
                    has_base = true;
                    groups::group_options_menu(s, gid).unwrap_or_else(|| Menu::new(t!("navigation.group.options")))
                } else if projectless {
                    has_base = true;
                    Menu::new(t!("navigation.section.noProject")).item(Item::new("new", t!("command.session.new")))
                } else if project_id.is_some() {
                    has_base = true;
                    Menu::new(t!("common.moreOptions"))
                        .item(Item::new("edit", t!("dialog.project.edit.title")))
                        .separator()
                        .item(Item::new("close", t!("common.close")))
                } else {
                    Menu::new(t!("common.moreOptions"))
                };
                if !unread.is_empty() || !read.is_empty() {
                    if has_base {
                        menu = menu.separator();
                    }
                    if !unread.is_empty() {
                        menu = menu.item(Item::new("sec:mark-read", t!("navigation.section.markAllRead")));
                    }
                    if !read.is_empty() {
                        menu = menu.item(Item::new("sec:mark-unread", t!("navigation.section.markAllUnread")));
                    }
                }
                let (gid, pid, srv, unread, read) = (group_id.clone(), project_id.clone(), server.clone(), Rc::clone(&unread), Rc::clone(&read));
                popup::open(s, menu, press, tx, move |s: &mut App, picked, tx| {
                    let Some(picked) = picked else { return };
                    tx.instant();
                    if let Some(g) = &gid
                        && groups::handle_group_option(s, g, picked, tx)
                    {
                        return;
                    }
                    match picked {
                        "new" => s.start_scratch(crate::start_location::Scratch::New, tx),
                        "edit" => {
                            if let Some(id) = &pid {
                                s.open_project_settings(&srv, id, tx);
                            }
                        }
                        "close" => {
                            if let Some(id) = &pid {
                                s.close_project(&srv, id, tx);
                            }
                        }
                        "sec:mark-read" => mark_section_read(s, &unread, true),
                        "sec:mark-unread" => mark_section_read(s, &read, false),
                        _ => {}
                    }
                });
            });
        }
        hdr
    })
}

fn mark_section_read(s: &mut App, keys: &[(ServerKey, SharedStr)], read: bool) {
    for (server, id) in keys {
        let _ = crate::servers::runtime::with_server(s, server, |s| {
            if read {
                crate::session_menu::unread::read(s, id);
            } else {
                let root = s.root_of(id).to_owned();
                crate::session_menu::unread::set(s, server, &root, true);
            }
        });
    }
}
