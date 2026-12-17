use std::rc::Rc;

use opencode_i18n::{plural, t};
use opencode_kit::model::SharedStr;
use opencode_kit::servers::ServerKey;
use opencode_ui::focus::FocusExt;
use opencode_ui::palette::Pal;
use opencode_ui::popup::{self, Item, Menu, MenuButton as _};
use rune::{El, Tx, el, icon, row, spacer, text};
use rune_theme_opencode::icons as ic;

use super::super::view_model::{DateSection, HiddenMark, Section, SectionHeading, StatusBucket};
use super::super::{groups, state_mut};
use super::SECTION_HEAD;
use crate::App;

pub(super) fn section_title(heading: &SectionHeading, enabled: bool) -> &str {
    match heading {
        SectionHeading::Pinned => t!("navigation.section.pinned"),
        SectionHeading::Status(StatusBucket::NeedsYou) if enabled => t!("navigation.section.attention"),
        SectionHeading::Status(StatusBucket::Idle) if enabled => t!("navigation.section.recent"),
        SectionHeading::Status(StatusBucket::NeedsYou) => t!("rune.navigation.section.needsYou"),
        SectionHeading::Status(StatusBucket::Running) => t!("navigation.section.running"),
        SectionHeading::Status(StatusBucket::Idle) => t!("rune.navigation.section.idle"),
        SectionHeading::Date(date) => date_title(*date),
        SectionHeading::Project { name, .. } if name.is_empty() => t!("navigation.section.noProject"),
        SectionHeading::Project { name, .. } | SectionHeading::Server { name } => name,
        SectionHeading::Group(g) => &g.name,
        SectionHeading::Running => t!("navigation.section.running"),
        SectionHeading::Archived => t!("navigation.section.archived"),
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

pub(super) fn has_options(s: &App, sec: &Section) -> bool {
    match &sec.heading {
        None => false,
        Some(SectionHeading::Group(_) | SectionHeading::Project { project_id: Some(_), .. }) => true,
        Some(SectionHeading::Project { project_id: None, .. }) if crate::start_location::no_project(s) => true,
        _ => !sec.unread.is_empty() || !sec.read.is_empty(),
    }
}

pub(super) fn render_section_header(s: &App, p: &Pal, sec: &Section) -> El {
    let enabled = s.settings.new_navigation.enabled;
    let font = if enabled { rune::TextStyle::new(13.0, 530.0).lh(16.0) } else { SECTION_HEAD };
    // Group ids are "group:{group}"; groups::finish_rename restores focus to this exact key.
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
            .child(groups::rename_field(p, field, font));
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
    let projectless = matches!(heading, SectionHeading::Project { project_id: None, .. }) && crate::start_location::no_project(s);
    let has_context = has_options(s, sec);
    let menu_key = (enabled && has_context).then(|| format!("nav-sec-menu-{}", sec.id));
    let menu_open = menu_key.as_ref().is_some_and(|key| s.popup.open_at(key));
    let show_options = menu_open || (menu_key.is_some() && session_view::style::hover_none());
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
            (sec.hidden_sessions.len(), sec.rows.len(), enabled, menu_open, show_options),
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
        let title = section_title(heading, enabled).to_owned();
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
            SectionHeading::Server { .. } => Some(el().key("server-icon").size(16.0, 16.0).center().child(icon(&ic::SERVER, if enabled { 16.0 } else { 12.0 }).color(p.icon_muted))),
            _ => None,
        };
        let tray = matches!(heading, SectionHeading::Running);
        let tray_label = (tray && sec.collapsed && sec.running > 0).then(|| plural!("navigation.running", sec.running));
        let label = tray_label.clone().unwrap_or(title);
        let has_leading = leading.is_some();
        let ring = || session_view::style::activity_ring_sized(p, if enabled { 14.0 } else { 12.0 });
        let hidden_mark = (!tray && !show_options).then_some(sec.hidden_mark).flatten().map(|m| match m {
            HiddenMark::Attention => el().size(7.0, 7.0).radius(3.5).fill(if enabled { p.warning } else { p.v1_icon_warning }),
            HiddenMark::Unread => el().size(7.0, 7.0).radius(3.5).fill(p.bg_accent),
            HiddenMark::Working => ring(),
        });
        let title_el = text(label.clone()).font(font).color(p.faint).shrink().min_w(0.0).truncate();
        let title_el = if enabled && sec.collapsible { title_el.group_color(p.text) } else { title_el };
        // Production keeps its count in place of the disclosure triangle.
        let collapsed_count = (!enabled && sec.collapsible && sec.collapsed).then(|| {
            el().key("count").w(24.0).center().child(
                text((sec.hidden_sessions.len() + sec.rows.len()).to_string()).font(font).color(p.faint),
            )
        });
        let title_el = if has_leading { title_el.ml(4.0) } else { title_el };
        let mut hdr = row()
            .key(hdr_key.clone())
            .label(label.clone())
            .w_full()
            .h(24.0)
            .pl(8.0)
            .pr(if enabled && !tray && (sec.collapsible || has_context) { 32.0 } else { 8.0 })
            .gap(4.0)
            .center_y()
            .radius(if enabled { 6.0 } else { 4.0 });
        // A header that can't fold (Group by Date's Today) is only its name (`SectionHeader`'s
        // fallback, `list.tsx`, `opencode#69418`).
        if sec.collapsible {
            hdr = hdr.role("button").focus_inset(p);
            if !enabled {
                hdr = hdr.hover(p.hover);
            }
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
                .child(text(running).font(font).color(p.faint))
                .child(icon(&ic::ARROW_DOWN_TO_LINE, 12.0).color(p.icon_muted));
        } else {
            if sec.collapsible {
                // Folding rides the list's growth springs: the rows close or open as the
                // sections below slide.
                hdr = hdr.expanded(!sec.collapsed).on_press(move |s: &mut App, _: &mut Tx| {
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
                    .children(tray_label.is_some().then(|| ring().ml(4.0)))
                    .child(spacer())
                    .children(hidden_draft.then(|| crate::view::sidebar::pins::draft_mark(p)))
                    .children(enabled.then(|| {
                        icon(&ic::CHEVRON_DOWN, 12.0).color(p.icon_muted)
                            .icon_rotation(if sec.collapsed { std::f32::consts::PI } else { 0.0 })
                    }))
            } else {
                hdr
                    .children(leading)
                    .child(title_el)
                    .children((enabled && sec.collapsible).then(|| {
                        icon(&ic::FILL_TRIANGLE_DOWN, 16.0).color(p.icon_muted)
                            .icon_rotation(if sec.collapsed { -std::f32::consts::FRAC_PI_2 } else { 0.0 })
                            .mirror_in_rtl()
                    }))
                    .child(spacer())
                    .children(hidden_draft.then(|| crate::view::sidebar::pins::draft_mark(p)))
                    .children(hidden_mark.map(|mark| {
                        if !enabled { return mark; }
                        let slot = el().pin(None, Some(0.0), Some(8.0), Some(0.0)).w(16.0).center().child(mark);
                        if has_context { slot.group_opacity(1.0, 0.0) } else { slot }
                    }))
                    .children(collapsed_count)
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
        let mut options = None;
        if let Some(server) = menu_server {
            let unread = Rc::clone(&sec.unread);
            let read = Rc::clone(&sec.read);
            let open = move |s: &mut App, anchor: rune::PopupAnchor, tx: &mut Tx| {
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
                let pick = move |s: &mut App, picked: Option<&str>, tx: &mut Tx| {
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
                        "sec:mark-read" => mark_section_read(s, &unread, true, tx),
                        "sec:mark-unread" => mark_section_read(s, &read, false, tx),
                        _ => {}
                    }
                };
                if enabled {
                    // Native menu conversion drops the group color swatches.
                    popup::open_drawn(s, menu.width(192.0).align(rune::Align::End).gap(4.0), anchor, tx, pick);
                } else {
                    popup::open(s, menu, anchor, tx, pick);
                }
            };
            if let Some(key) = menu_key {
                let trigger = open.clone();
                let dots = crate::view::home::projects::icon_button(p, &key, t!("common.moreOptions"), &ic::OUTLINE_DOTS, menu_open)
                    .size(24.0, 24.0).focusable(true).focus_inset(p)
                    .menu_button(key.clone(), move |s: &mut App, tx| trigger(s, key.clone().into(), tx));
                let dots = if show_options { dots } else { dots.group_opacity(0.0, 1.0) };
                options = Some(el().pin(None, Some(0.0), Some(2.0), None).child(dots));
            }
            hdr = hdr.on_secondary_press(move |s: &mut App, press, tx| open(s, press.into(), tx));
        }
        if enabled {
            row().w_full().h(24.0).hover_group_focus().child(hdr).children(options)
        } else {
            hdr
        }
    })
}

fn mark_section_read(s: &mut App, keys: &[(ServerKey, SharedStr)], read: bool, tx: &mut Tx) {
    let mut count = 0usize;
    for (server, id) in keys {
        let _ = crate::servers::runtime::with_server(s, server, |s| {
            count += 1;
            if read {
                crate::session_menu::unread::read(s, id);
            } else {
                let root = s.root_of(id).to_owned();
                crate::session_menu::unread::set(s, server, &root, true);
            }
        });
    }
    if s.settings.new_navigation.enabled && count > 0 {
        let message = if read {
            plural!("navigation.announce.markedAllRead", count)
        } else {
            plural!("navigation.announce.markedAllUnread", count)
        };
        tx.announce(message, rune::LiveRegion::Polite);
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
            .h(28.0)
            .px(8.0)
            .center_y()
            .radius(6.0)
            .hover_group_focus()
            .hover(p.hover)
            .focus_inset(p)
            .on_press(move |s: &mut App, tx: &mut Tx| super::show_more(s, &sec_id, tx))
            .child(text(t!("navigation.section.showMore")).font(crate::view::UI).color(p.faint).group_color(p.text))
    })
}
