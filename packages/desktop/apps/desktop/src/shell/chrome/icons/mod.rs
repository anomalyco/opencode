//! Project icons (`project-icon`) in this app's palette: soft candy dome tiles by default,
//! or the finish the Project icons knob picks.

use opencode_kit::model::Project;
use project_icon::{Finish, Look, Palette, Style};
use rune::{Cx, El, el};
use rune_knobs::{Group, Knob};

use crate::App;
use crate::palette::Pal;

mod stories;

/// How project icons catch the light (`project_icon::Finish`). Soft candy dome by default;
/// Candy, Glass and Flat stay a pick away.
pub const FINISH: Knob = Knob::choice("Icon finish", &Finish::NAMES, 0).about("How project icons catch the light").hints(&[
    "Whisper tile, curved top glaze, fading rim",
    "Glossy top band, deep body, shadow",
    "iOS's soft highlight and fading edge",
    "Desktop's flat tile and solid ring",
]);

pub const GROUP: Group = Group::new("Project icons", "sidebar", &[FINISH]);

rune_register::register!(crate::knobs::GROUP_LIST: Group = [GROUP]);

pub fn finish(s: &App) -> Finish {
    Finish::ALL.get(s.diag.knobs.get(&FINISH).round() as usize).copied().unwrap_or_default()
}

pub fn palette(p: &Pal) -> Palette {
    Palette {
        dark: p.dark,
        forced: p.forced,
        avatars: p.avatars,
        fg: p.avatar_fg,
        ink: p.text,
        bg: p.bg_base,
        tile: p.layer3,
        ring: if p.forced { p.q.border_strong } else { p.ring },
    }
}

/// Before a frame: images and SVGs rasterize for the screen and zoom, in the knob's finish.
pub fn prepare(s: &App, cx: &Cx<App>) {
    s.appearance_state.icons.set_scale(cx.env().scale);
    s.appearance_state.icons.set_look(Look::style(Style::Desktop));
    s.appearance_state.icons.set_finish(finish(s));
}

/// A project's 16 pt icon, or its letter tile for `name` when the project isn't known.
pub fn badge(s: &App, p: &Pal, project: Option<&Project>, name: &str) -> El {
    let pal = palette(p);
    match project {
        Some(x) => s.appearance_state.icons.view(&pal, x, 16.0),
        None => s.appearance_state.icons.view(&pal, project_icon::Project::named(name), 16.0),
    }
}

/// [`badge`] for a tab avatar, with an optional `1..=9` shortcut number revealed while Mod is held (#63089).
pub fn tab_badge(s: &App, p: &Pal, project: Option<&Project>, name: &str, shortcut: Option<usize>, show_hints: bool) -> El {
    let pal = palette(p);
    let label = shortcut.map(|n| n.to_string());
    match project {
        Some(x) => s.appearance_state.icons.view_with_label(&pal, x, 16.0, label.as_deref(), show_hints),
        None => s.appearance_state.icons.view_with_label(&pal, project_icon::Project::named(name), 16.0, label.as_deref(), show_hints),
    }
}

/// Crisp `1..=9` shortcut keycap for tabs without a project (such as unsent drafts) while Mod is held.
pub fn shortcut_badge(p: &Pal, shortcut: usize) -> El {
    project_icon::shortcut(&palette(p), &shortcut.to_string(), 16.0)
}

/// A session row's avatar (`SessionTabAvatarView`): the project's badge, the open-tab bar 6 before
/// it when `open`, and the unread dot on its corner when `unread`, cut clear of the badge.
pub fn session_avatar(s: &App, p: &Pal, project: Option<&Project>, name: &str, open: bool, unread: bool) -> El {
    let face = if unread {
        let project = project.map(Into::into).unwrap_or_else(|| project_icon::Project::named(name));
        s.appearance_state.icons.unread_face(&palette(p), project)
    } else { badge(s, p, project, name) };
    let mut avatar = el().key("badge").size(16.0, 16.0).child(face);
    if open {
        // `h-3 w-0.5 rounded-[2px] bg-v2-background-bg-layer-04`, 6 before the avatar, centred.
        avatar = avatar.child(el().key("open").absolute(-6.0, 2.0).size(2.0, 12.0).radius(2.0).fill(p.q.layer4));
    }
    if unread {
        // `project-avatar.css:122-133`: a 6 pt `bg-accent` dot centred on the corner.
        // The corner is the physical top right in either direction, as the cutout's.
        avatar = avatar.child(el().key("unread").absolute(13.0, -3.0).size(6.0, 6.0).radius(3.0).fill(p.bg_accent).unmirrored());
    }
    avatar
}
