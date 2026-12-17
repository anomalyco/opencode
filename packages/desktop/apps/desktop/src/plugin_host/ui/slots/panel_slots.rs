//! Shell slots for session location menus and side/split/bottom panel strips and New tab views:
//! `session.location.menu`, `session.panel.end`, `session.panel.new`, and `session.panel.new.list`.

use opencode_plugin_spec::SlotName;
use rune::El;
use rune_psychoscript::Data;

use super::{hash_f64_bits, hash_of, norm_opt_str, opt_str, render_ordered, slot_surfaces_version, some_slots};
use crate::App;
use crate::palette::Pal;
use crate::panels::SessionPane;
use crate::plugin_host::services::map;

fn pane_name(pane: SessionPane) -> &'static str {
    match pane {
        SessionPane::Side => "side",
        SessionPane::Split => "split",
        SessionPane::Bottom => "bottom",
    }
}

fn session_directory<'a>(app: &'a App, session: &str) -> &'a str {
    app.session_untracked(session)
        .map_or("", |s| s.directory.as_str())
}

/// Plugins' `session.location.menu` slot rows appended inside a session's location popup menu.
pub fn location_menu_slots(app: &App, p: &Pal, session: &str, directory: &str) -> Vec<El> {
    let Some(found) = some_slots(app, SlotName::SessionLocationMenu.as_str()) else {
        return Vec::new();
    };
    let server = norm_opt_str(Some(crate::servers::runtime::active(app).as_str()));
    let ph = hash_of(&(server, session, directory));
    render_ordered(app, p, found, |id| format!("slot:session.location.menu:{id}:{session}"), ph, || {
        map([
            ("sessionId", Data::String(session.to_owned())),
            ("directory", Data::String(directory.to_owned())),
            ("server", opt_str(server)),
            ("shown", Data::Bool(true)),
        ])
    })
}

/// Version hash for `session.panel.end` so panel tab-bar memos stay zero-cost when unused.
pub fn panel_end_slots_version(app: &App) -> u64 {
    slot_surfaces_version(app, SlotName::SessionPanelEnd)
}

/// Plugins' `session.panel.end` slot actions mounted at the trailing end of a pane's tab strip.
pub fn panel_end_slots(app: &App, p: &Pal, session: &str, pane: SessionPane) -> Vec<El> {
    let Some(found) = some_slots(app, SlotName::SessionPanelEnd.as_str()) else {
        return Vec::new();
    };
    let server = norm_opt_str(Some(crate::servers::runtime::active(app).as_str()));
    let dir = session_directory(app, session);
    let pane_s = pane_name(pane);
    let ph = hash_of(&(server, session, dir, pane_s));
    render_ordered(app, p, found, |id| format!("slot:session.panel.end:{id}:{session}:{pane_s}"), ph, || {
        map([
            ("sessionId", Data::String(session.to_owned())),
            ("directory", Data::String(dir.to_owned())),
            ("server", opt_str(server)),
            ("pane", Data::String(pane_s.to_owned())),
        ])
    })
}

fn render_panel_new(app: &App, p: &Pal, at: SlotName, session: &str, pane: SessionPane, width: f32) -> Vec<El> {
    let name = at.as_str();
    let Some(found) = some_slots(app, name) else {
        return Vec::new();
    };
    let server = norm_opt_str(Some(crate::servers::runtime::active(app).as_str()));
    let dir = session_directory(app, session);
    let pane_s = pane_name(pane);
    let w = f64::from(width.max(0.0));
    let ph = hash_of(&(server, session, dir, pane_s, hash_f64_bits(w)));
    render_ordered(app, p, found, |id| format!("slot:{name}:{id}:{session}:{pane_s}"), ph, || {
        map([
            ("sessionId", Data::String(session.to_owned())),
            ("directory", Data::String(dir.to_owned())),
            ("server", opt_str(server)),
            ("pane", Data::String(pane_s.to_owned())),
            ("width", Data::Number(w)),
        ])
    })
}

/// Plugins' `session.panel.new` slot content mounted above launcher cards in a pane's New tab view.
pub fn panel_new_slots(app: &App, p: &Pal, session: &str, pane: SessionPane, width: f32) -> Vec<El> {
    render_panel_new(app, p, SlotName::SessionPanelNew, session, pane, width)
}

/// Plugins' `session.panel.new.list` slot content mounted below launcher cards in a pane's New tab view.
pub fn panel_new_list_slots(app: &App, p: &Pal, session: &str, pane: SessionPane, width: f32) -> Vec<El> {
    render_panel_new(app, p, SlotName::SessionPanelNewList, session, pane, width)
}