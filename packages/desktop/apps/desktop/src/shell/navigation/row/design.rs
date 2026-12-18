//! One session row design per combination of the sidebar's Show on row options (Time, Project,
//! Server), as picked from the sidebar row permutations review.

use opencode_feature_settings::new_navigation::NavigationSettings;
use opencode_ui::palette::Pal;
use rune::{Color, El, TextStyle, icon, row, text};
use rune_theme_opencode::icons as ic;

use super::items::SUB_META;
use crate::view::sidebar::section_head::fade;

/// The gap between a two-line row's lines: 3 pt more than the review's mocks, so the lines read apart.
const LINE_GAP: f32 = 3.0;
const TWO_LINE_H: f32 = 6.0 + 16.0 + LINE_GAP + 16.0 + 6.0;
const TIME: TextStyle = SUB_META.features("'tnum' 1");
/// About 44% of a row's second line at the sidebar's usual width, so a host keeps its name beside a long project.
const HOST_MAX: f32 = 112.0;

/// What the Show on row menu turns on. Server counts only while more than one server is connected.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub(crate) struct Shown {
    pub(crate) time: bool,
    pub(crate) project: bool,
    pub(crate) server: bool,
}

impl Shown {
    pub(crate) fn of(nav: &NavigationSettings, servers: usize) -> Self {
        Self { time: nav.show_time, project: nav.show_project, server: nav.show_server && servers > 1 }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) enum Design {
    /// Project tile, title, status.
    Plain,
    /// Project tile, title, a time column, status.
    Time,
    /// Title and status; the project's name below. A row that names its project needs no tile.
    Project,
    /// Title with a server tag, status.
    Server,
    /// Title, a time column, status; the project's name below.
    TimeProject,
    /// Project tile, title, a time column, status; the server below.
    TimeServer,
    /// Title and status; the project and the server at opposite ends below.
    ProjectServer,
    /// A time gutter, then title and status over "server / project".
    All,
}

impl Design {
    /// A section headed by a project or a server leaves that item off its rows.
    pub(crate) fn of(shown: Shown, under_project: bool, under_server: bool) -> Self {
        match (shown.time, shown.project && !under_project, shown.server && !under_server) {
            (false, false, false) => Self::Plain,
            (true, false, false) => Self::Time,
            (false, true, false) => Self::Project,
            (false, false, true) => Self::Server,
            (true, true, false) => Self::TimeProject,
            (true, false, true) => Self::TimeServer,
            (false, true, true) => Self::ProjectServer,
            (true, true, true) => Self::All,
        }
    }

    pub(crate) fn two_line(self) -> bool {
        !matches!(self, Self::Plain | Self::Time | Self::Server)
    }

    pub(crate) fn height(self) -> f32 {
        match self {
            _ if self.two_line() => TWO_LINE_H,
            Self::Server => 30.0,
            _ => 28.0,
        }
    }

    /// Whether the project's 16 pt tile leads the row.
    pub(super) fn tile(self) -> bool {
        matches!(self, Self::Plain | Self::Time | Self::TimeServer)
    }

    pub(super) fn shows_time(self) -> bool {
        matches!(self, Self::Time | Self::TimeProject | Self::TimeServer | Self::All)
    }

    pub(super) fn shows_server(self) -> bool {
        matches!(self, Self::Server | Self::TimeServer | Self::ProjectServer | Self::All)
    }

    /// The age sits in a column between the title and the status mark (or, for `All`, leads the row).
    pub(super) fn time_column(self) -> bool {
        matches!(self, Self::Time | Self::TimeProject | Self::TimeServer)
    }

    /// The split second lines (project below, project and server apart) sit 1 pt lower and pad 1 pt less below.
    fn split(self) -> bool {
        matches!(self, Self::Project | Self::ProjectServer)
    }

    pub(super) fn line_gap(self) -> f32 {
        if self.split() { LINE_GAP + 1.0 } else { LINE_GAP }
    }

    pub(super) fn pad_bottom(self) -> f32 {
        if self.split() { 5.0 } else { 6.0 }
    }

    pub(super) fn gap(self) -> f32 {
        if self == Self::All { 9.0 } else { 8.0 }
    }

    /// Height of the title's lane: the server tag is 18 pt.
    pub(super) fn lane_h(self) -> f32 {
        if self == Self::Server { 18.0 } else { 16.0 }
    }

    /// The row's second line, under the title.
    pub(super) fn second_line(self, p: &Pal, project: &str, server: Option<&str>, meta: Color) -> Option<El> {
        let line = row().key("line2").w_full().h(16.0).center_y();
        let server = server.unwrap_or_default();
        Some(match self {
            Self::Project => line.gap(8.0).child(meta_text(project, meta)),
            Self::TimeProject => line.gap(5.0).pr(22.0).child(meta_text(project, meta)),
            Self::TimeServer => line.gap(5.0).pr(22.0).child(host(p, server, true, meta).shrink()),
            Self::ProjectServer => line
                .gap(8.0)
                .pr(22.0)
                .justify_between()
                .child(meta_text(project, meta))
                .child(host(p, server, true, meta).max_w(HOST_MAX)),
            Self::All => line
                .gap(5.0)
                .pr(22.0)
                .child(host(p, server, false, p.muted).max_w(HOST_MAX))
                .child(text("/").font(SUB_META).color(p.icon_faint))
                .child(meta_text(project, meta)),
            Self::Plain | Self::Time | Self::Server => return None,
        })
    }
}

/// The age, right-aligned in a 26 pt column so short ages line up; longer ones widen it.
pub(super) fn time_label(age: &str, color: Color) -> El {
    row().key("time").min_w(26.0).h(16.0).justify_end().center_y().child(text(age.to_owned()).font(TIME).color(color))
}

/// The server's name in a tag at the end of the title's lane.
pub(super) fn server_tag(p: &Pal, name: &str) -> El {
    row()
        .key("server-tag")
        .ml(6.0)
        .max_w(84.0)
        .h(18.0)
        .px(5.0)
        .gap(4.0)
        .center_y()
        .radius(4.0)
        .fill(p.hover)
        .child(icon(&ic::SERVER, 12.0).color(p.icon_muted))
        .child(fade(text(name.to_owned()).font(SUB_META).color(p.muted).shrink().min_w(0.0), SUB_META).dir(rune::Direction::Auto))
}

fn host(p: &Pal, name: &str, glyph: bool, color: Color) -> El {
    row()
        .gap(4.0)
        .center_y()
        .min_w(0.0)
        .children(glyph.then(|| icon(&ic::SERVER, 12.0).color(p.icon_muted)))
        .child(fade(text(name.to_owned()).font(SUB_META).color(color).shrink().min_w(0.0), SUB_META).dir(rune::Direction::Auto))
}

fn meta_text(s: &str, color: Color) -> El {
    fade(text(s.to_owned()).font(SUB_META).color(color).shrink().min_w(0.0), SUB_META).dir(rune::Direction::Auto)
}