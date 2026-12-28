use std::rc::Rc;

use opencode_i18n::{plural, t};
use opencode_kit::model::Project;
use opencode_kit::servers::ServerKey;
use opencode_ui::focus::FocusExt;
use opencode_ui::palette::Pal;
use opencode_ui::popup::{self, Item, Menu};
use opencode_ui::virtual_key::with_prefixed_key;
use rune::{El, Tx, el, icon, row, spacer, text};
use rune_kit::shell::TabItemStatus;
use rune_theme_opencode::icons as ic;

use super::super::view_model::{DateSection, HiddenMark, Section, SectionHeading, StatusBucket};
use super::super::{state, state_mut};
use crate::App;
use crate::view::sidebar::project_head;
use crate::view::sidebar::section_head;

fn section_title(heading: &SectionHeading) -> String {
    match heading {
        SectionHeading::Status(StatusBucket::NeedsYou) => t!("navigation.status.unread").to_owned(),
        SectionHeading::Status(StatusBucket::NeedsAttention) => t!("sidebar.inbox.section.needsAttention").to_owned(),
        SectionHeading::Status(StatusBucket::Running) => t!("navigation.section.running").to_owned(),
        SectionHeading::Status(StatusBucket::Idle) => t!("navigation.section.recent").to_owned(),
        SectionHeading::Date(date) => date_title(*date).to_owned(),
        SectionHeading::Project { name, .. } if name.is_empty() => t!("navigation.section.noProject").to_owned(),
        SectionHeading::Project { name, .. } | SectionHeading::Server { name } | SectionHeading::User { name, .. } => name.clone(),
        SectionHeading::Running => t!("navigation.section.running").to_owned(),
        SectionHeading::Hidden => t!("rune.navigation.section.hidden").to_owned(),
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

/// `options` puts the List options button at the header's right end (the first heading shown).
pub(super) fn render_section_header(s: &App, p: &Pal, sec: &Section, options: bool) -> El {
    let Some(heading) = &sec.heading else {
        return with_prefixed_key("nav-sec-hdr-", &sec.id, |key| el().key(key).w_full());
    };
    let (active_proj, parked_proj): (Option<&Project>, Option<(&ServerKey, &str)>) = match heading {
        SectionHeading::Project { server, project_id: Some(pid), .. } => {
            let active_srv = crate::servers::runtime::active(s);
            match server {
                Some(srv) if srv != active_srv => (None, Some((srv, pid.as_str()))),
                _ => (s.project(pid), None),
            }
        }
        _ => (None, None),
    };
    let icons_ver = matches!(heading, SectionHeading::Project { project_id: Some(_), .. }).then(|| {
        let _ = &*s.appearance_state.icons;
        (rune::Tracked::id(&s.appearance_state.icons), rune::Tracked::version(&s.appearance_state.icons))
    });
    let has_marks = !sec.unread.is_empty();
    // Recent can be cleared out in one go: each session comes back on its next reply.
    let hide_all = matches!(heading, SectionHeading::Status(StatusBucket::Idle)) && !(sec.unread.is_empty() && sec.read.is_empty());
    // A project's group, in either sort, has the project's + and menu (`project_head`).
    let project = matches!(heading, SectionHeading::Project { .. });
    let showing_closed = project && state(s).show_closed.contains(&sec.id);
    let has_context = project || has_marks || hide_all;
    let menu_server: Option<&ServerKey> = has_context.then(|| match heading {
        SectionHeading::Project { server: Some(srv), .. } => srv,
        _ => crate::servers::runtime::active(s),
    });
    let hdr_ver = {
        use std::hash::{DefaultHasher, Hash, Hasher};
        fn hash_proj(h: &mut DefaultHasher, pr: Option<&Project>) {
            pr.map(|x| {
                (x.id.as_str(), x.name.as_str(), x.directory.as_str(), x.icon.source(&x.id), x.icon.color.as_str())
            })
            .hash(h);
        }
        let mut h = DefaultHasher::new();
        (
            (p.theme, p.generation, p.dark, p.forced, p.readable, opencode_ui::readability::stamp()),
            opencode_i18n::locale().id(),
            opencode_ui::scroller::device_scale().to_bits(),
            icons_ver,
            (sec.id.as_str(), sec.collapsible, sec.collapsed, sec.running, sec.hidden_mark.map(|m| m as u8)),
            (sec.hidden_sessions.len(), sec.rows.len()),
            menu_server.map(ServerKey::as_str),
            s.settings.new_navigation.show_count,
            session_view::style::hover_none(),
            (showing_closed, options, options && s.popup.open_at(super::super::customize::ANCHOR)),
        )
            .hash(&mut h);
        if let Some((srv, pid)) = parked_proj {
            s.checkout.with_parked_project(srv, pid, |pr| hash_proj(&mut h, pr));
        } else {
            hash_proj(&mut h, active_proj);
        }
        match heading {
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
            SectionHeading::User { id, name } => (4u8, id.as_str(), name.as_str()).hash(&mut h),
            SectionHeading::Running => 5u8.hash(&mut h),
            SectionHeading::Hidden => 6u8.hash(&mut h),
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
    with_prefixed_key("nav-sec-hdr-", &sec.id, |hdr_key| rune::memo(hdr_key, hdr_ver, || {
        let title = section_title(heading);
        let parked = parked_proj.and_then(|(srv, pid)| s.checkout.parked_project(srv, pid));
        let proj = parked.as_ref().or(active_proj);
        let owner = match (heading, proj, menu_server) {
            (SectionHeading::Project { project_id: Some(_), .. }, Some(pr), Some(srv)) => Some((srv.clone(), pr.clone())),
            _ => None,
        };
        let closed_toggle = owner.as_ref().map(|_| {
            let toggle_id = sec.id.clone();
            let label = t!("rune.navigation.section.hidden");
            let help = label.clone();
            row()
                .key("project-closed-toggle")
                .role("button")
                .label_static(label)
                .help(help)
                .size(28.0, 28.0)
                .center()
                .radius(4.0)
                .focus_inset(p)
                .hover(p.hover)
                .press(p.pressed)
                .fill(if showing_closed { p.pressed } else { rune::Color::TRANSPARENT })
                .on_press(move |s: &mut App, _: &mut Tx| {
                    let set = &mut state_mut(s).show_closed;
                    if !set.remove(&toggle_id) {
                        set.insert(toggle_id.clone());
                    }
                })
                .child(
                    icon(
                        if showing_closed { &super::super::row_actions::EYE } else { &super::super::row_actions::EYE_OFF },
                        14.0,
                    )
                    .color(if showing_closed { p.text } else { p.icon_muted }),
                )
        });
        let sec_id = sec.id.clone();
        // Match `packages/app/src/shell/navigation/list.tsx` (`SectionView` `leading`): project
        // avatar or server icon, followed by title.
        let tray = matches!(heading, SectionHeading::Running);
        let leading = match heading {
            SectionHeading::Project { project_id: Some(_), name, .. } => {
                Some(section_head::project_badge_slot(crate::icons::badge(s, p, proj, name)))
            }
            SectionHeading::Project { project_id: None, .. } => {
                Some(section_head::project_badge_slot(icon(&ic::FOLDER, 16.0).color(p.icon_muted)))
            }
            SectionHeading::Server { .. } => Some(el().key("server-icon").size(16.0, 16.0).center().child(icon(&ic::SERVER, 12.0).color(p.icon_muted))),
            _ => None,
        };
        let label = title;
        let has_leading = leading.is_some();
        let running_group = tray || matches!(heading, SectionHeading::Status(StatusBucket::Running));
        let title_el = section_head::heading(label.clone(), section_head::heading_ink(p), (sec.collapsible && !tray).then_some(p.muted), has_leading);
        // Collapsed sections show their count badge after their name, and their rolled-up status
        // in the end slot, matching Manual's headers (`sections::header`).
        // Collapsed, Group by Status's Running keeps its name with only a spinner on the right.
        let status = if running_group {
            (sec.collapsed && sec.running > 0).then_some(TabItemStatus::Busy)
        } else {
            sec.hidden_mark.map(|m| match m {
                HiddenMark::Attention => TabItemStatus::Attention,
                HiddenMark::Unread => TabItemStatus::Unread,
                HiddenMark::Working => TabItemStatus::Busy,
            })
        };
        let end = section_head::tail(match &owner {
            Some((server, project)) => crate::view::sidebar::sections::project_end_slot(p, status, server.clone(), project.clone(), closed_toggle),
            None => crate::view::sidebar::sections::head_end_slot(p, status, false),
        });
        let collapsed_count = section_head::folded_count(s, p, sec.collapsible && sec.collapsed, sec.hidden_sessions.len() + sec.rows.len());
        let mut hdr = section_head::motion(
            row()
                .key(hdr_key)
                .label(label.clone())
                .w_full()
                .h(if tray { 32.0 } else { section_head::H })
                // The tray spans the sidebar's full width, so its header adds back the sidebar's insets.
                .pl(section_head::PAD_START + if tray { crate::view::sidebar::INSET_START } else { 0.0 })
                .gap(section_head::GAP)
                .center_y()
                .radius(if tray { 0.0 } else { section_head::RADIUS }),
        );
        // A header that can't fold (Group by Date's Today) is only its name (`SectionHeader`'s
        // fallback, `list.tsx`, `opencode#69418`).
        if sec.collapsible {
            hdr = hdr.role("button").hover(p.hover).focus_inset(p);
        }
        let marked = status.is_some();
        let hdr_end;
        if let SectionHeading::Project { shelf: Some(link), .. } = heading {
            let running = plural!("navigation.running", link.count);
            let shelf_id = sec.id.clone();
            let target = format!("nav-row-{}", link.first_uid);
            hdr = hdr
                .label(format!("{label}, {running}"))
                .on_press(move |s: &mut App, tx: &mut Tx| {
                    if super::group_drag::take_press(s, &shelf_id) {
                        return;
                    }
                    tx.instant();
                    state_mut(s).collapsed.remove("working");
                    tx.scroll_into_view_in(super::SHELF_SCROLL_KEY, target.clone());
                    tx.focus_when_shown(target.clone(), true);
                })
                .children(leading)
                .child(title_el)
                .child(spacer())
                .child(text(running).font(section_head::LABEL).color(p.faint))
                .child(icon(&ic::ARROW_DOWN_TO_LINE, 12.0).color(p.icon_muted));
            (hdr, hdr_end) = section_head::end(s, p, hdr, end, marked, options, sec.collapsed);
        } else {
            if sec.collapsible {
                // Folding rides the list's growth springs: the rows close or open as the
                // sections below slide.
                hdr = hdr.expanded(!sec.collapsed).on_press(move |s: &mut App, _: &mut Tx| {
                    if super::group_drag::take_press(s, &sec_id) {
                        return;
                    }
                    let c = &mut state_mut(s).collapsed;
                    if !c.remove(&sec_id) {
                        c.insert(sec_id.clone());
                    }
                });
            }
            hdr = if tray {
                hdr.child(title_el).child(section_head::count_badge(p, sec.hidden_sessions.len() + sec.rows.len())).child(spacer())
            } else {
                hdr.children(leading).child(title_el).children(collapsed_count).child(spacer())
            };
            (hdr, hdr_end) = section_head::end(s, p, hdr, end, marked, options && !tray, sec.collapsed);
        }
        // A project's group moves by its header (`group_drag`).
        if matches!(heading, SectionHeading::Project { .. }) {
            let drag_id = sec.id.clone();
            hdr = hdr.on_drag(move |s: &mut App, d: &mut rune::Drag, tx: &mut Tx| super::group_drag::on_drag(s, &drag_id, d, tx));
        }
        hdr = hdr.pr(hdr_end + if tray { crate::view::sidebar::INSET_END + crate::view::sidebar::GAP_ROOM } else { 0.0 });
        if let Some(server) = menu_server {
            let server = server.clone();
            let unread = Rc::clone(&sec.unread);
            let read = Rc::clone(&sec.read);
            let (fold_id, folded, name) = (sec.id.clone(), sec.collapsed, label.clone());
            hdr = hdr.on_secondary_press(move |s: &mut App, press, tx| {
                let fold_id = fold_id.clone();
                let fold: Rc<dyn Fn(&mut App, &mut Tx)> = Rc::new(move |s: &mut App, _: &mut Tx| {
                    let c = &mut state_mut(s).collapsed;
                    if !c.remove(&fold_id) {
                        c.insert(fold_id.clone());
                    }
                });
                if project {
                    let group = project_head::Group {
                        server: server.clone(),
                        name: name.clone(),
                        project: owner.clone().map(|(_, project)| project),
                        unread: unread.to_vec(),
                        clear: project_head::Clear::Hide(unread.iter().chain(read.iter()).cloned().collect()),
                        collapsed: folded,
                        fold,
                    };
                    return project_head::open_menu(s, group, press.into(), tx);
                }
                let mut menu = Menu::new(t!("common.moreOptions"));
                if !unread.is_empty() {
                    menu = menu.item(Item::new("sec:mark-read", t!("navigation.section.markAllRead")));
                }
                if hide_all {
                    if !unread.is_empty() {
                        menu = menu.separator();
                    }
                    let fold = if folded { t!("rune.navigation.section.expand") } else { t!("rune.navigation.section.collapse") };
                    menu = menu.item(Item::new("sec:fold", fold)).submenu(
                        "sec:hide-all",
                        t!("rune.navigation.section.hideAll"),
                        super::super::row_actions::hide_menu(t!("rune.navigation.section.hideAll"), false),
                    );
                }
                let (unread, read) = (Rc::clone(&unread), Rc::clone(&read));
                popup::open(s, menu, press, tx, move |s: &mut App, picked, tx| {
                    let Some(picked) = picked else { return };
                    tx.instant();
                    match picked {
                        "sec:mark-read" => project_head::mark_read(s, &unread),
                        "sec:fold" => fold(s, tx),
                        hide if hide.starts_with("hide:") => {
                            let keys: Vec<_> = unread.iter().chain(read.iter()).cloned().collect();
                            project_head::hide_all(s, &keys, hide, tx);
                        }
                        _ => {}
                    }
                });
            });
        }
        hdr
    }))
}
