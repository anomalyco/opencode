use std::rc::Rc;

use opencode_i18n::{plural, t};
use opencode_kit::model::{Project, SharedStr};
use opencode_kit::servers::ServerKey;
use opencode_ui::focus::FocusExt;
use opencode_ui::palette::Pal;
use opencode_ui::popup::{self, Item, Menu};
use opencode_ui::virtual_key::with_prefixed_key;
use rune::{El, Tx, el, icon, row, spacer, text};
use rune_kit::shell::TabItemStatus;
use rune_theme_opencode::icons as ic;

use super::super::view_model::{DateSection, HiddenMark, Section, SectionHeading, StatusBucket};
use super::super::state_mut;
use crate::App;
use crate::view::sidebar::section_head;

fn section_title(heading: &SectionHeading) -> String {
    match heading {
        SectionHeading::Status(StatusBucket::NeedsYou) => t!("navigation.status.unread").to_owned(),
        SectionHeading::Status(StatusBucket::Running) => t!("navigation.section.running").to_owned(),
        SectionHeading::Status(StatusBucket::Idle) => t!("navigation.section.recent").to_owned(),
        SectionHeading::Date(date) => date_title(*date).to_owned(),
        SectionHeading::Project { name, .. } if name.is_empty() => t!("navigation.section.noProject").to_owned(),
        SectionHeading::Project { name, .. } | SectionHeading::Server { name } | SectionHeading::User { name, .. } => name.clone(),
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
    let projectless = matches!(heading, SectionHeading::Project { project_id: None, .. }) && crate::start_location::no_project(s);
    // Recent can be cleared out in one go: each session comes back on its next reply.
    let hide_all = matches!(heading, SectionHeading::Status(StatusBucket::Idle)) && !(sec.unread.is_empty() && sec.read.is_empty());
    let has_context = projectless || matches!(heading, SectionHeading::Project { project_id: Some(_), .. }) || has_marks || hide_all;
    let menu_server: Option<&ServerKey> = has_context.then(|| match heading {
        SectionHeading::Project { server: Some(srv), project_id: Some(_), .. } => srv,
        _ => crate::servers::runtime::active(s),
    });
    let hidden_draft = sec.collapsed
        && sec.hidden_sessions.iter().any(|(srv, id)| crate::view::sidebar::pins::session_has_draft(s, srv, id, false));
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
            (sec.id.as_str(), sec.collapsible, sec.collapsed, sec.running, sec.hidden_mark.map(|m| m as u8), hidden_draft),
            (sec.hidden_sessions.len(), sec.rows.len()),
            projectless,
            menu_server.map(ServerKey::as_str),
            (options, options && s.popup.open_at(super::super::customize::ANCHOR)),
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
    with_prefixed_key("nav-sec-hdr-", &sec.id, |hdr_key| rune::memo(hdr_key, hdr_ver, || {
        let title = section_title(heading);
        let sec_id = sec.id.clone();
        // Match `packages/app/src/shell/navigation/list.tsx` (`SectionView` `leading`): project
        // avatar or server icon, followed by title and chevron.
        let leading = match heading {
            SectionHeading::Project { project_id: Some(_), name, .. } => {
                let parked = parked_proj.and_then(|(srv, pid)| s.checkout.parked_project(srv, pid));
                let proj = parked.as_ref().or(active_proj);
                Some(el().key("avatar").size(16.0, 16.0).center().child(crate::icons::badge(s, p, proj, name)))
            }
            SectionHeading::Project { project_id: None, .. } if projectless => {
                Some(el().key("no-project-icon").size(16.0, 16.0).center().child(icon(&ic::FOLDER, 14.0).color(p.icon_muted)))
            }
            SectionHeading::Server { .. } => Some(el().key("server-icon").size(16.0, 16.0).center().child(icon(&ic::SERVER, 12.0).color(p.icon_muted))),
            _ => None,
        };
        let tray = matches!(heading, SectionHeading::Running);
        let label = title;
        let has_leading = leading.is_some();
        let running_group = tray || matches!(heading, SectionHeading::Status(StatusBucket::Running));
        let title_el = section_head::label(label.clone(), p.muted, has_leading);
        // No chevron: a collapsed section shows how many sessions it holds in a badge after its
        // name, and its status in the end slot, as Manual's headers do (`sections::header`).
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
        let end = section_head::tail(
            hidden_draft.then(|| crate::view::sidebar::pins::draft_mark(p)),
            crate::view::sidebar::sections::head_end_slot(p, status, false),
        );
        let count_badge = |count: usize| section_head::count_badge(p, count);
        let collapsed_count = (sec.collapsible && sec.collapsed).then(|| count_badge(sec.hidden_sessions.len() + sec.rows.len()));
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
                    if super::super::group_drag::take_press(s, &shelf_id) {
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
                    if super::super::group_drag::take_press(s, &sec_id) {
                        return;
                    }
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
                hdr.child(title_el).child(count_badge(sec.hidden_sessions.len() + sec.rows.len())).child(spacer())
            } else {
                hdr.children(leading).child(title_el).children(collapsed_count).child(spacer())
            };
            (hdr, hdr_end) = section_head::end(s, p, hdr, end, marked, options && !tray, sec.collapsed);
        }
        // A project's group moves by its header (`group_drag`).
        if matches!(heading, SectionHeading::Project { .. }) {
            let drag_id = sec.id.clone();
            hdr = hdr.on_drag(move |s: &mut App, d: &mut rune::Drag, tx: &mut Tx| super::super::group_drag::on_drag(s, &drag_id, d, tx));
        }
        hdr = hdr.pr(hdr_end + if tray { crate::view::sidebar::INSET_END + crate::view::sidebar::GAP_ROOM } else { 0.0 });
        let project_id = match heading {
            SectionHeading::Project { project_id: Some(pid), .. } => Some(pid.clone()),
            _ => None,
        };
        if let Some(server) = menu_server {
            let server = server.clone();
            let unread = Rc::clone(&sec.unread);
            let read = Rc::clone(&sec.read);
            let (fold_id, folded) = (sec.id.clone(), sec.collapsed);
            hdr = hdr.on_secondary_press(move |s: &mut App, press, tx| {
                let mut has_base = false;
                let mut menu = if projectless {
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
                if !unread.is_empty() {
                    if has_base {
                        menu = menu.separator();
                    }
                    if !unread.is_empty() {
                        menu = menu.item(Item::new("sec:mark-read", t!("navigation.section.markAllRead")));
                    }
                }
                if hide_all {
                    if has_base || !unread.is_empty() {
                        menu = menu.separator();
                    }
                    let fold = if folded { t!("rune.navigation.section.expand") } else { t!("rune.navigation.section.collapse") };
                    menu = menu.item(Item::new("sec:fold", fold)).submenu(
                        "sec:hide-all",
                        t!("rune.navigation.section.hideAll"),
                        super::super::row_actions::hide_menu(t!("rune.navigation.section.hideAll"), false),
                    );
                }
                let (pid, srv, unread, read, fold_id) = (project_id.clone(), server.clone(), Rc::clone(&unread), Rc::clone(&read), fold_id.clone());
                popup::open(s, menu, press, tx, move |s: &mut App, picked, tx| {
                    let Some(picked) = picked else { return };
                    tx.instant();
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
                        "sec:fold" => {
                            let c = &mut state_mut(s).collapsed;
                            if !c.remove(&fold_id) {
                                c.insert(fold_id.clone());
                            }
                        }
                        hide if hide.starts_with("hide:") => hide_section(s, unread.iter().chain(read.iter()), hide, tx),
                        _ => {}
                    }
                });
            });
        }
        hdr
    }))
}

fn hide_section<'a>(s: &mut App, keys: impl Iterator<Item = &'a (ServerKey, SharedStr)>, picked: &str, tx: &mut Tx) {
    let now = s.now_minute_ms();
    for (server, id) in keys {
        super::super::row_actions::apply_hide(s, server, id, now, picked, tx);
    }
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
