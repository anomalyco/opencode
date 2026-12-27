//! A project's group header in either sort (Recent's `SectionHeading::Project`, Manual's Group by
//! Project): the + at its end that starts a session in the project, and its right-click menu
//! (New session, Mark all as read, Collapse or Expand, Hide all ▸ in Recent or Close all in
//! Manual, Edit project, Reveal, Close).

use std::rc::Rc;

use opencode_i18n::t;
use opencode_kit::model::{Project, SharedStr};
use opencode_kit::servers::ServerKey;
use opencode_ui::focus::FocusExt;
use opencode_ui::palette::Pal;
use opencode_ui::popup::{self, Item, Menu};
use rune::{El, PopupAnchor, Tx, icon, row};
use rune_theme_opencode::icons as ic;

use crate::App;

/// How a group's sessions all leave the list: Recent hides them, Manual (its open tabs) closes them.
pub(crate) enum Clear {
    Hide(Vec<(ServerKey, SharedStr)>),
    Close(Vec<String>),
}

/// What a project header's menu acts on, gathered when it opens.
pub(crate) struct Group {
    pub server: ServerKey,
    pub name: String,
    /// Where the group's new session starts; none for sessions in no project.
    pub project: Option<Project>,
    /// The group's unread sessions, shown or folded away.
    pub unread: Vec<(ServerKey, SharedStr)>,
    pub clear: Clear,
    pub collapsed: bool,
    /// Folds or unfolds the group in its own list.
    pub fold: Rc<dyn Fn(&mut App, &mut Tx)>,
}

/// A new session in `project` on `server`, as the project's own New session does.
pub(crate) fn new_session(s: &mut App, server: &ServerKey, project: &Project, tx: &mut Tx) {
    tx.instant();
    crate::projects::ProjectsHost::open_draft_in(s, server, &project.directory, tx);
}

/// The header's + button, `size` square: a new session in `project` on `server`.
pub(crate) fn new_button(p: &Pal, size: f32, server: ServerKey, project: Project) -> El {
    row()
        .key("new")
        .role("button")
        .label(format!("{}: {}", t!("command.session.new"), project.name))
        .help(t!("command.session.new"))
        .size(size, size)
        .center()
        .radius(4.0)
        .focus_inset(p)
        .hover(p.hover)
        .press(p.pressed)
        .on_press(move |s: &mut App, tx: &mut Tx| new_session(s, &server, &project, tx))
        .child(icon(&ic::PLUS, 14.0).color(p.icon_muted))
}

/// Reveal only reaches this computer's folders: a project on the app's own server.
fn can_reveal(s: &App, server: &ServerKey) -> bool {
    crate::servers::runtime::active(s) == server && matches!(&*s.source, crate::Source::Live { server, .. } if server.is_local())
}

/// Opens project group `g`'s menu at `at`.
pub(crate) fn open_menu(s: &mut App, g: Group, at: PopupAnchor, tx: &mut Tx) {
    let mut menu = Menu::new(g.name.clone()).min_width(192.0);
    if g.project.is_some() {
        menu = menu.item(Item::new("new", t!("command.session.new"))).separator();
    }
    if !g.unread.is_empty() {
        menu = menu.item(Item::new("read", t!("navigation.section.markAllRead")));
    }
    let fold = if g.collapsed { t!("rune.navigation.section.expand") } else { t!("rune.navigation.section.collapse") };
    menu = menu.item(Item::new("fold", fold));
    match &g.clear {
        Clear::Hide(keys) if !keys.is_empty() => {
            let hide = t!("rune.navigation.section.hideAll");
            menu = menu.submenu("hide", hide, crate::shell::navigation::hide_menu(hide, false));
        }
        Clear::Close(uids) if !uids.is_empty() => {
            menu = menu.item(Item::new("close-all", opencode_i18n::plural!("rune.sections.closeAll", uids.len())));
        }
        _ => {}
    }
    if g.project.is_some() {
        menu = menu.separator().item(Item::new("edit", t!("dialog.project.edit.title")));
        if can_reveal(s, &g.server) {
            menu = menu.item(Item::new("reveal", crate::view::location_card::reveal_label()));
        }
        menu = menu.separator().item(Item::new("close", t!("common.close")));
    }
    tx.instant();
    popup::open(s, menu, at, tx, move |s: &mut App, picked, tx| {
        let Some(picked) = picked else { return };
        tx.instant();
        let before = (*s.route).clone();
        let project = g.project.as_ref();
        match picked {
            "new" => {
                if let Some(pr) = project {
                    new_session(s, &g.server, pr, tx);
                }
            }
            "read" => mark_read(s, &g.unread),
            "fold" => (g.fold)(s, tx),
            "edit" => {
                if let Some(pr) = project {
                    s.open_project_settings(&g.server, &pr.id, tx);
                }
            }
            "reveal" => {
                if let Some(pr) = project {
                    crate::view::location_card::reveal_project(s, pr);
                }
            }
            "close" => {
                if let Some(pr) = project {
                    if matches!(g.clear, Clear::Hide(_)) {
                        close_group(s, &g.server, &pr.id, tx);
                    } else {
                        s.close_project(&g.server, &pr.id, tx);
                    }
                }
            }
            "close-all" => {
                if let Clear::Close(uids) = &g.clear {
                    crate::tabs::sections::close_tabs(s, uids, tx);
                }
            }
            hide => {
                if let Clear::Hide(keys) = &g.clear {
                    hide_all(s, keys, hide, tx);
                }
            }
        }
        crate::shell::navigation::archive::animate_unless_switched(s, &before, tx);
    });
}

pub(crate) use crate::shell::navigation::row_actions::hide_all;

/// Recent groups by authenticated endpoint and project ID. Close only that group's checkouts.
pub(crate) fn close_group(s: &mut App, server: &ServerKey, id: &str, tx: &mut Tx) {
    let (input, _) = crate::shell::navigation::cached_view(s);
    s.close_project(server, id, tx);
    for key in input.aliases.endpoints.keys() {
        if key != server && input.endpoint(key) == input.endpoint(server)
            && input.sessions.iter().any(|row| &row.server == key && row.project_id.as_deref() == Some(id))
        {
            s.close_project(key, id, tx);
        }
    }
}

/// Marks each of `keys` read, here and on its server.
pub(crate) fn mark_read(s: &mut App, keys: &[(ServerKey, SharedStr)]) {
    for (server, id) in keys {
        let _ = crate::servers::runtime::with_server(s, server, |s| crate::session_menu::unread::read(s, id));
    }
}