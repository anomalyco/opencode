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
use super::super::state_mut;
use super::SECTION_HEAD;
use crate::App;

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
    let hdr_key = format!("nav-sec-hdr-{}", sec.id);
    let Some(heading) = &sec.heading else {
        return el().key(hdr_key).w_full();
    };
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
    let has_marks = !sec.unread.is_empty();
    let projectless = matches!(heading, SectionHeading::Project { project_id: None, .. }) && crate::start_location::no_project(s);
    // Recent can be cleared out in one go: each session comes back on its next reply.
    let hide_all = matches!(heading, SectionHeading::Status(StatusBucket::Idle)) && !(sec.unread.is_empty() && sec.read.is_empty());
    let has_context = projectless || matches!(heading, SectionHeading::Project { project_id: Some(_), .. }) || has_marks || hide_all;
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
            (sec.hidden_sessions.len(), sec.rows.len()),
            (proj_key, projectless),
            menu_server.as_ref().map(ServerKey::as_str),
            (options, options && s.popup.open_at(super::super::customize::ANCHOR)),
        )
            .hash(&mut h);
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
    rune::memo(hdr_key.as_str(), hdr_ver, || {
        let title = section_title(heading);
        let sec_id = sec.id.clone();
        // Match `packages/app/src/shell/navigation/list.tsx` (`SectionView` `leading`): project
        // avatar or server icon, followed by title and chevron.
        let leading = match heading {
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
        let label = title;
        let has_leading = leading.is_some();
        // Collapsed, Group by Status's Running keeps its name with only a spinner on the right.
        let running_group = tray || matches!(heading, SectionHeading::Status(StatusBucket::Running));
        let hidden_mark = (!tray && !running_group).then_some(sec.hidden_mark).flatten().map(|m| el().size(16.0, 16.0).center().child(match m {
            HiddenMark::Attention => el().size(7.0, 7.0).radius(3.5).fill(p.v1_icon_warning),
            HiddenMark::Unread => el().size(7.0, 7.0).radius(3.5).fill(p.bg_accent),
            HiddenMark::Working => session_view::style::activity_ring_sized(p, 12.0),
        }));
        // Classic Electron sidebar headings (SectionHeader / GroupHeader) are medium weight in text-muted.
        let title_el = text(label.clone()).font(SECTION_HEAD).color(p.muted).shrink().min_w(0.0).truncate();
        // No chevron: a collapsed section shows how many sessions it holds in a badge after its name.
        let running_mark = (running_group && sec.collapsed && sec.running > 0)
            .then(|| el().key("count").size(16.0, 16.0).center().child(session_view::style::activity_ring_sized(p, 14.0)));
        let count_badge = |count: usize| {
            el().key("count-badge").h(14.0).min_w(14.0).px(4.0).radius(7.0).fill(p.layer2).center().ml(2.0)
                .child(text(count.to_string()).font(rune::TextStyle::new(10.0, 530.0).lh(10.0).features("\"tnum\"")).color(p.faint))
        };
        let collapsed_count = (sec.collapsible && sec.collapsed).then(|| count_badge(sec.hidden_sessions.len() + sec.rows.len()));
        let title_el = if has_leading { title_el.ml(4.0) } else { title_el };
        let mut hdr = row()
            .key(hdr_key.clone())
            .label(label.clone())
            .w_full()
            .h(if tray { 32.0 } else { 24.0 })
            // The tray spans the sidebar's full width, so its header adds back the sidebar's insets.
            .pl(8.0 + if tray { crate::view::sidebar::INSET_START } else { 0.0 })
            // A row's status mark sits in a 16 pt box `ROW_END_PAD` from the edge; the header's marks
            // line up with it. With no mark, 2 pt centres the 24 pt options button on that column.
            .pr(if hidden_mark.is_some() || running_mark.is_some() { super::super::row_actions::ROW_END_PAD } else if options { 2.0 } else { 8.0 }
                + if tray { crate::view::sidebar::INSET_END + crate::view::sidebar::GAP_ROOM } else { 0.0 })
            .gap(4.0)
            .center_y()
            .radius(if tray { 0.0 } else { 4.0 });
        // A header that can't fold (Group by Date's Today) is only its name (`SectionHeader`'s
        // fallback, `list.tsx`, `opencode#69418`).
        if sec.collapsible {
            hdr = hdr.role("button").hover(p.hover).focus_inset(p);
        }
        // Folded, the header holding List options shows the button only while it's hovered (or
        // its menu is open).
        let options_on_hover = options && sec.collapsed && !s.popup.open_at(super::super::customize::ANCHOR);
        if options_on_hover {
            hdr = hdr.hover_group();
        }
        let options_btn = || {
            let btn = super::super::customize::button(s, p);
            if options_on_hover { btn.group_opacity(0.0, 1.0) } else { btn }
        };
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
                .child(icon(&ic::ARROW_DOWN_TO_LINE, 12.0).color(p.icon_muted))
                .children(options.then(options_btn));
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
                    .child(count_badge(sec.hidden_sessions.len() + sec.rows.len()))
                    .child(spacer())
                    .children(running_mark)
            } else {
                hdr
                    .children(leading)
                    .child(title_el)
                    .children(collapsed_count)
                    .child(spacer())
                    // The options button goes before the marks, so they stay on the rows' status column.
                    .children(options.then(options_btn))
                    .children(hidden_mark)
                    .children(running_mark)
            };
        }
        let project_id = match heading {
            SectionHeading::Project { project_id: Some(pid), .. } => Some(pid.clone()),
            _ => None,
        };
        if let Some(server) = menu_server {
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
    })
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
