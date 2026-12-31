//! Project icons (`project-icon`) in this app's palette: soft candy dome tiles.

use opencode_kit::model::Project;
use opencode_ui::style::{DOT_BADGE, Dot, status_dot};
use project_icon::{Finish, Look, Palette, Style};
use rune::{Cx, El, el};

use crate::App;
use crate::palette::Pal;

#[cfg(all(not(target_arch = "wasm32"), feature = "stories"))]
mod stories;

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

/// Before a frame: images and SVGs rasterize for the screen and zoom, in soft candy.
pub fn prepare(s: &App, cx: &Cx<App>) {
    s.appearance_state.icons.set_scale(cx.env().scale);
    s.appearance_state.icons.set_look(Look::style(Style::Desktop));
    s.appearance_state.icons.set_finish(Finish::Dome);
}

/// A project's 16 pt icon, or its letter tile for `name` when the project isn't known.
pub fn badge(s: &App, p: &Pal, project: Option<&Project>, name: &str) -> El {
    badge_at(s, p, project, name, 16.0)
}

/// [`badge`] at `size` pt.
pub fn badge_at(s: &App, p: &Pal, project: Option<&Project>, name: &str, size: f32) -> El {
    let pal = palette(p);
    match project {
        Some(x) => s.appearance_state.icons.view(&pal, x, size),
        None => s.appearance_state.icons.view(&pal, project_icon::Project::named(name), size),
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
/// it when `open`, and the status dot on its corner when `dot` is set, cut clear of the badge.
/// The bar only shows where open tabs are a visible list (Tabs or Sidebar › Manual); under
/// Sidebar › Recent every session opened becomes a tab, so it would mark nearly every row.
pub fn session_avatar(s: &App, p: &Pal, project: Option<&Project>, name: &str, open: bool, dot: Option<Dot>) -> El {
    let face = if dot.is_some() {
        let project = project.map(Into::into).unwrap_or_else(|| project_icon::Project::named(name));
        s.appearance_state.icons.unread_face(&palette(p), project)
    } else { badge(s, p, project, name) };
    let mut avatar = el().key("badge").size(16.0, 16.0).a11y_hidden().child(face);
    if open && !s.settings.new_navigation.recent_list() {
        // `h-3 w-0.5 rounded-[2px] bg-v2-background-bg-layer-04`, 6 before the avatar, centred.
        avatar = avatar.child(el().key("open").absolute(-6.0, 2.0).size(2.0, 12.0).radius(2.0).fill(p.q.layer4));
    }
    if let Some(dot) = dot {
        // `project-avatar.css:122-133`: a 6 pt status dot centred on the corner, sharing the tab
        // strip and sidebar's `dot_color` (accent for unread, warning for attention).
        // The corner is the physical top right in either direction, as the cutout's.
        avatar = avatar.child(status_dot(p, dot, DOT_BADGE).absolute(13.0, -3.0).unmirrored());
    }
    avatar
}
