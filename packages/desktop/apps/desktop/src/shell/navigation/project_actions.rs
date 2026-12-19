//! Configurable quick actions on project headings.

use opencode_feature_settings::new_navigation::ProjectRowAction;
use opencode_i18n::t;
use opencode_kit::servers::ServerKey;
use opencode_ui::focus::FocusExt;
use opencode_ui::palette::Pal;
use rune::{El, Tx, el, icon, row};
use rune_theme_opencode::icons as ic;

use super::{project_order, row_actions};
use crate::App;

pub(crate) fn buttons(s: &App, p: &Pal, server: &ServerKey, project: &str, directory: Option<&str>) -> Option<El> {
    let folder_id = project_order::id(server.as_str(), project);
    let pinned = project_order::preferences().pinned(&folder_id);
    let mut bar = row().key("project-actions").gap(row_actions::ACTION_GAP).center_y();
    let mut count = 0;
    for &action in &s.settings.new_navigation.project_actions {
        if action == ProjectRowAction::NewSession && directory.is_none() {
            continue;
        }
        count += 1;
        let (glyph, label) = match action {
            ProjectRowAction::Pin => (
                &row_actions::PIN,
                if pinned { t!("navigation.rowAction.undo.pin") } else { t!("navigation.rowAction.pin") },
            ),
            ProjectRowAction::NewSession => (&ic::EDIT, action.label()),
            ProjectRowAction::Edit => (&ic::SETTINGS_GEAR, action.label()),
            ProjectRowAction::Close => (&ic::XMARK_SMALL, action.label()),
        };
        let (server, project, folder_id, directory) =
            (server.clone(), project.to_owned(), folder_id.clone(), directory.map(str::to_owned));
        bar = bar
            .child(
                el()
                    .key(format!("project-action-{}-{folder_id}", action.name()))
                    .role("button")
                    .label_static(label)
                    .help(label)
                    .focusable(true)
                    .size(row_actions::ACTION_BTN, row_actions::ACTION_BTN)
                    .radius(4.0)
                    .center()
                    .focus_inset(p)
                    .hover(p.layer2)
                    .on_press(move |s: &mut App, tx: &mut Tx| {
                        tx.instant();
                        match action {
                            ProjectRowAction::Pin => project_order::toggle_pin(s, &folder_id),
                            ProjectRowAction::NewSession => {
                                if let Some(dir) = &directory {
                                    crate::servers::runtime::switch(s, &server);
                                    s.new_session_in(dir, tx);
                                }
                            }
                            ProjectRowAction::Edit => s.open_project_settings(&server, &project, tx),
                            ProjectRowAction::Close => s.close_project(&server, &project, tx),
                        }
                    })
                    .child(icon(glyph, 13.0).color(p.icon_muted)),
            );
    }
    if count == 0 {
        return None;
    }
    Some(if session_view::style::hover_none() { bar } else { bar.group_opacity(0.0, 1.0) })
}
