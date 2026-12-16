use std::rc::Rc;

use opencode_i18n::{plural, t};
use opencode_kit::model::SharedStr;
use opencode_kit::servers::ServerKey;
use opencode_ui::focus::FocusExt;
use opencode_ui::palette::Pal;
use opencode_ui::popup::{self, Item, Menu};
use rune::{El, Tx, el, icon, row, spacer, text};
use rune_theme_opencode::icons as ic;

use super::super::view_model::{DateSection, HiddenMark, Section, SectionHeading, StatusBucket};
use super::super::{groups, state_mut};
use super::SECTION_HEAD;
use crate::App;
use crate::view::UI_SMALL;

fn section_title(heading: &SectionHeading) -> String {
    match heading {
        SectionHeading::Pinned => t!("navigation.section.pinned").to_owned(),
        SectionHeading::Status(StatusBucket::Attention) => t!("navigation.section.attention").to_owned(),
        SectionHeading::Status(StatusBucket::Running) => t!("navigation.section.running").to_owned(),
        SectionHeading::Status(StatusBucket::Recent) => t!("navigation.section.recent").to_owned(),
        SectionHeading::Date(date) => date_title(*date).to_owned(),
        SectionHeading::Project { name, .. } if name.is_empty() => t!("navigation.section.noProject").to_owned(),
        SectionHeading::Project { name, .. } | SectionHeading::Server { name } => name.clone(),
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
            let active_srv = crate::servers::runtime::active(s);
            match server {
                Some(srv) if srv != active_srv => s.checkout.parked_project(srv, pid),
                _ => s.project(pid).cloned(),
            }
        }
        _ => None,
    };
    let icons_ver = matches!(heading, SectionHeading::Project { project_id: Some(_), .. }).then(|| {
        let _ = &*s.appearance_state.icons;
        (rune::Tracked::id(&s.appearance_state.icons), rune::Tracked::version(&s.appearance_state.icons))
    });
    let has_marks = !sec.unread.is_empty() || !sec.read.is_empty();
    let projectless = matches!(heading, SectionHeading::Project { project_id: None, .. }) && crate::start_location::no_project(s);
    let has_context = projectless || matches!(heading, SectionHeading::Group(_) | SectionHeading::Project { project_id: Some(_), .. }) || has_marks;
    let menu_server = has_context.then(|| match heading {
        SectionHeading::Project { server: Some(srv), project_id: Some(_), .. } => srv.clone(),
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
            (proj_key, projectless),
            menu_server.as_ref().map(ServerKey::as_str),
        )
            .hash(&mut h);
        match heading {
            SectionHeading::Pinned => 0u8.hash(&mut h),
            SectionHeading::Status(b) => (1u8, *b as u8).hash(&mut h),
            SectionHeading::Project { server, project_id, name, shelf } => (
                2u8,
                server.as_ref().map(ServerKey::as_str),
                project_id.as_deref(),
                name.as_str(),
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
        let title = section_title(heading);
        let sec_id = sec.id.clone();
        // Match `packages/app/src/shell/navigation/list.tsx` (`SectionView` `leading`): 10x10 group
        // square (`GroupSquare`), project avatar, or server icon, followed by title and chevron.
        let leading = match heading {
            SectionHeading::Group(g) => Some(crate::view::sidebar::pinned_area::group_square(g.color, p.dark)),
            SectionHeading::Project { project_id: Some(_), name, .. } => {
                Some(el().key("avatar").size(16.0, 16.0).center().child(crate::icons::badge(s, p, proj.as_ref(), name)))
            }
            SectionHeading::Project { project_id: None, .. } if projectless => {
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
        let title_el = text(label.clone()).font(SECTION_HEAD).color(p.faint).shrink().min_w(0.0).truncate();
        let title_el = if has_leading { title_el.ml(4.0) } else { title_el };
        let mut hdr = row()
            .key(hdr_key.clone())
            .label(label.clone())
            .w_full()
            .h(24.0)
            .px(8.0)
            .gap(4.0)
            .center_y()
            .radius(4.0);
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
                .child(icon(&ic::ARROW_DOWN_TO_LINE, 12.0).color(p.icon_muted));
        } else {
            if sec.collapsible {
                hdr = hdr.expanded(!sec.collapsed).on_press(move |s: &mut App, tx: &mut Tx| {
                    tx.instant();
                    let c = &mut state_mut(s).collapsed;
                    if !c.remove(&sec_id) {
                        c.insert(sec_id.clone());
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
                    .child(
                        icon(&ic::CHEVRON_DOWN, 12.0)
                            .color(p.icon_muted)
                            .icon_rotation(if sec.collapsed { std::f32::consts::PI } else { 0.0 }),
                    )
            } else {
                hdr
                    .children(leading)
                    .child(title_el)
                    .children(sec.collapsible.then(|| {
                        icon(&ic::FILL_TRIANGLE_DOWN, 12.0)
                            .color(p.icon_muted)
                            .icon_rotation(if sec.collapsed { -std::f32::consts::FRAC_PI_2 } else { 0.0 })
                            .mirror_in_rtl()
                    }))
                    .child(spacer())
                    .children(hidden_draft.then(|| crate::view::sidebar::pins::draft_mark(p)))
                    .children(hidden_mark)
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

pub(super) fn render_more_row(p: &Pal, sec: &Section) -> El {
    let more_key = format!("nav-more-{}", sec.id);
    let ver = {
        use std::hash::{DefaultHasher, Hash, Hasher};
        let mut h = DefaultHasher::new();
        (
            (p.theme, p.generation, p.dark, p.forced, p.readable, opencode_ui::readability::stamp()),
            opencode_i18n::locale().id(),
            opencode_ui::scroller::device_scale().to_bits(),
            sec.id.as_str(),
        )
            .hash(&mut h);
        h.finish()
    };
    rune::memo(more_key.as_str(), ver, || {
        let sec_id = sec.id.clone();
        row()
            .key(more_key.clone())
            .role("button")
            .label_static(t!("navigation.section.showMore"))
            .w_full()
            .h(26.0)
            .px(8.0)
            .center_y()
            .radius(6.0)
            .hover(p.hover)
            .focus_inset(p)
            .on_press(move |s: &mut App, tx: &mut Tx| {
                tx.instant();
                *state_mut(s).expanded.entry(sec_id.clone()).or_insert(0) += 1;
            })
            .child(text(t!("navigation.section.showMore")).font(UI_SMALL).color(p.faint))
    })
}
