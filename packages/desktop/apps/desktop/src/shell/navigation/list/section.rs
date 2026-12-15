use std::rc::Rc;

use opencode_i18n::{plural, t};
use opencode_kit::model::SharedStr;
use opencode_kit::servers::ServerKey;
use opencode_ui::focus::FocusExt;
use opencode_ui::palette::Pal;
use opencode_ui::popup::{self, Item, Menu};
use rune::{El, Tx, el, icon, row, spacer, text};
use rune_theme_opencode::icons as ic;

use super::super::view_model::{HiddenMark, Section, SectionHeading, StatusBucket};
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
        SectionHeading::Project { name, .. } if name.is_empty() => t!("navigation.section.noProject").to_owned(),
        SectionHeading::Project { name, .. } | SectionHeading::Server { name } => name.clone(),
        SectionHeading::Group(g) => g.name.clone(),
        SectionHeading::Running => t!("navigation.section.running").to_owned(),
        SectionHeading::Archived => t!("navigation.section.archived").to_owned(),
    }
}

pub(super) fn render_section_header(s: &App, p: &Pal, sec: &Section) -> El {
    let Some(heading) = &sec.heading else {
        return el().key(format!("nav-sec-hdr-{}", sec.id)).w_full();
    };
    let title = section_title(heading);
    let sec_id = sec.id.clone();
    // Match `packages/app/src/shell/navigation/list.tsx` (`SectionView` `leading`): 10x10 group
    // square (`GroupSquare`), project avatar, or server icon, followed by title and chevron.
    let leading = match heading {
        SectionHeading::Group(g) => Some(crate::view::sidebar::pinned_area::group_square(g.color, p.dark)),
        SectionHeading::Project { server, project_id: Some(pid), name, .. } => {
            let active_srv = crate::servers::runtime::active(s);
            let proj = match server {
                Some(srv) if srv != active_srv => s.checkout.parked_project(srv, pid),
                _ => s.project(pid).cloned(),
            };
            Some(el().key("avatar").size(16.0, 16.0).center().child(crate::icons::badge(s, p, proj.as_ref(), name)))
        }
        SectionHeading::Server { .. } => Some(el().key("server-icon").size(16.0, 16.0).center().child(icon(&ic::SERVER, 12.0).color(p.icon_muted))),
        _ => None,
    };
    if let SectionHeading::Group(g) = heading
        && let Some(field) = groups::editing(s, &g.id)
    {
        return row()
            .key(format!("nav-sec-hdr-{}", sec.id))
            .w_full()
            .h(24.0)
            .px(8.0)
            .gap(4.0)
            .center_y()
            .radius(4.0)
            .children(leading)
            .child(groups::rename_field(p, field, SECTION_HEAD));
    }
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
        .key(format!("nav-sec-hdr-{}", sec.id))
        .role("button")
        .w_full()
        .h(24.0)
        .px(8.0)
        .gap(4.0)
        .center_y()
        .radius(4.0)
        .hover(p.hover)
        .focus_inset(p);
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
        hdr = hdr.label(label).expanded(!sec.collapsed).on_press(move |s: &mut App, tx: &mut Tx| {
            tx.instant();
            let c = &mut state_mut(s).collapsed;
            if !c.remove(&sec_id) {
                c.insert(sec_id.clone());
            }
        });
        hdr = if tray {
            hdr
                .child(title_el)
                .children(tray_label.is_some().then(|| session_view::style::activity_ring_sized(p, 12.0).ml(4.0)))
                .child(spacer())
                .child(
                    icon(&ic::CHEVRON_DOWN, 12.0)
                        .color(p.icon_muted)
                        .icon_rotation(if sec.collapsed { std::f32::consts::PI } else { 0.0 }),
                )
        } else {
            hdr
                .children(leading)
                .child(title_el)
                .child(
                    icon(&ic::FILL_TRIANGLE_DOWN, 12.0)
                        .color(p.icon_muted)
                        .icon_rotation(if sec.collapsed { -std::f32::consts::FRAC_PI_2 } else { 0.0 })
                        .mirror_in_rtl(),
                )
                .child(spacer())
                .children(hidden_mark)
        };
    }
    let has_marks = !sec.unread.is_empty() || !sec.read.is_empty();
    let group_id = if let SectionHeading::Group(g) = heading { Some(g.id.clone()) } else { None };
    let (project_server, project_id) = match heading {
        SectionHeading::Project { server, project_id: Some(pid), .. } => (server.clone(), Some(pid.clone())),
        _ => (None, None),
    };
    if let Some(rename_id) = group_id.clone() {
        hdr = hdr.on_double_press(move |s: &mut App, tx: &mut Tx| {
            groups::start_rename(s, &rename_id, tx);
        });
    }
    if group_id.is_some() || project_id.is_some() || has_marks {
        let unread = Rc::clone(&sec.unread);
        let read = Rc::clone(&sec.read);
        let server = project_server.unwrap_or_else(|| crate::servers::runtime::active(s).clone());
        hdr = hdr.on_secondary_press(move |s: &mut App, press, tx| {
            let mut has_base = false;
            let mut menu = if let Some(gid) = &group_id {
                has_base = true;
                groups::group_options_menu(s, gid).unwrap_or_else(|| Menu::new(t!("navigation.group.options")))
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
    let sec_id = sec.id.clone();
    row()
        .key(format!("nav-more-{}", sec.id))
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
}
