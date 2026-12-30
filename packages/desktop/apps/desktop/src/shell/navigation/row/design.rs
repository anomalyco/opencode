//! One session row design per combination of the sidebar's Show on row options (Time, Project,
//! Icon, Server), as picked from the sidebar row permutations review.

use opencode_feature_settings::new_navigation::NavigationSettings;
use opencode_ui::metrics_cache::StampCache;
use opencode_ui::palette::Pal;
use rune::{Color, El, TextStyle, row, text};

use super::items::SUB_META;
use crate::view::sidebar::section_head::fade;

/// The gap between a two-line row's lines: 3 pt more than the review's mocks, so the lines read apart.
pub(crate) const LINE_GAP: f32 = 3.0;
pub(crate) const TWO_LINE_H: f32 = 6.0 + 16.0 + LINE_GAP + 16.0 + 6.0;
const TIME: TextStyle = SUB_META.features("'tnum' 1");
/// About 44% of a row's second line at the sidebar's usual width, so a host keeps its name beside a long project.
const HOST_MAX: f32 = 112.0;

/// What the Show on row menu turns on. Server counts only while more than one server is connected.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub(crate) struct Shown {
    pub(crate) time: bool,
    pub(crate) project: bool,
    pub(crate) icon: bool,
    pub(crate) server: bool,
}

impl Shown {
    pub(crate) fn of(nav: &NavigationSettings, servers: usize) -> Self {
        Self {
            time: nav.show_time,
            project: nav.show_project,
            icon: nav.show_icon,
            server: nav.show_server && servers > 1,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) struct Design {
    time: bool,
    project: bool,
    server: bool,
    icon: bool,
}

impl Design {
    /// A draft's row: one line, no leading project tile.
    pub(crate) const PLAIN: Self = Self { time: false, project: false, server: false, icon: false };

    /// A section headed by a project or a server leaves that item off its rows.
    pub(crate) fn of(shown: Shown, under_project: bool, under_server: bool) -> Self {
        Self {
            time: shown.time,
            project: shown.project && !under_project,
            server: shown.server && !under_server,
            icon: shown.icon,
        }
    }

    /// Whatever Show on row adds goes on a second line, so the title's line keeps only the status;
    /// the age alone stays on the title's line, in the status's slot.
    pub(crate) fn two_line(self) -> bool {
        self.project || self.server
    }

    /// The age to show in the end slot, which it takes only when there's no status in it.
    pub(crate) fn slot_age(self, age: Option<&str>, has_status: bool) -> Option<&str> {
        age.filter(|_| self.time && !self.project && !self.server && !has_status)
    }

    pub(crate) fn height(self) -> f32 {
        if self.two_line() { TWO_LINE_H } else { 28.0 }
    }

    /// Whether the project's 16 pt tile leads the row, independently of whether its name is shown.
    pub(crate) fn tile(self) -> bool {
        self.icon
    }

    pub(crate) fn shows_time(self) -> bool {
        self.time
    }

    pub(crate) fn shows_project(self) -> bool {
        self.project
    }

    pub(crate) fn shows_server(self) -> bool {
        self.server
    }

    pub(super) fn line_gap(self) -> f32 {
        LINE_GAP
    }

    pub(super) fn pad_bottom(self) -> f32 {
        6.0
    }

    pub(super) fn gap(self) -> f32 {
        8.0
    }

    /// The row's second line, left-aligned: "server / project" (or whichever is shown), with the
    /// age at the line's end beside them, or alone at its start.
    pub(crate) fn second_line(self, p: &Pal, project: &str, server: Option<&str>, age: Option<&str>, meta: Color) -> Option<El> {
        if !self.two_line() {
            return None;
        }
        let server = server.filter(|_| self.shows_server());
        let project = self.shows_project().then_some(project);
        let age = age.filter(|_| self.shows_time()).map(|a| text(a).key("time").font(TIME).color(meta));
        let line = row().key("line2").w_full().h(16.0).gap(8.0).center_y();
        if server.is_none() && project.is_none() {
            return Some(line.children(age));
        }
        let place = row()
            .key("where")
            .grow(1.0)
            .shrink()
            .min_w(0.0)
            .gap(5.0)
            .center_y()
            .children(server.map(|name| {
                let name = meta_text(name, meta);
                if project.is_some() { name.max_w(HOST_MAX) } else { name }
            }))
            .children((server.is_some() && project.is_some()).then(|| text("/").font(SUB_META).color(p.icon_faint)))
            .children(project.map(|name| meta_text(name, meta)));
        Some(line.child(place).children(age))
    }
}

/// The age in a row's end slot: as wide as the slot (`slot_w`) or the age, whichever is wider,
/// and right-aligned, so it ends where the slot does.
pub(crate) fn slot_age_el(age: &str, slot_w: f32, color: Color) -> El {
    let w = slot_age_width(age).max(slot_w);
    row().key("age").w(w).h(16.0).center_y().justify_end().a11y_hidden().child(text(age).font(TIME).color(color))
}

const AGE_WIDTH_CACHE_CAP: usize = 64;
const AGE_WIDTH_MAX_BYTES: usize = 32;

thread_local! {
    static AGE_W: StampCache<Box<str>, f32, AGE_WIDTH_CACHE_CAP> = const { StampCache::new() };
}

/// Releases the sidebar age-width cache and its backing map allocation.
pub(crate) fn clear_age_width_cache() { AGE_W.try_with(StampCache::clear).ok(); }

/// Approximate heap bytes retained by the sidebar age-width measurement cache.
#[cfg(feature = "perf-monitor")]
pub(crate) fn age_width_cache_bytes() -> usize {
    AGE_W.try_with(|cache| cache.estimated_bytes(|age| age.len())).unwrap_or(0)
}

fn measure_age_width(age: &str) -> f32 { rune::text::measure(age, &[], TIME, None).0.ceil() }

/// The age's width in the end slot.
pub(crate) fn slot_age_width(age: &str) -> f32 {
    if age.len() > AGE_WIDTH_MAX_BYTES {
        return measure_age_width(age);
    }
    AGE_W
        .try_with(|cache| {
            cache.get_or_measure_with(
                age,
                |cached, query: &&str| &**cached == *query,
                Box::from,
                clear_age_width_cache,
                || { let w = measure_age_width(age); Some((w, !w.is_nan())) },
            )
        })
        .ok()
        .flatten()
        .unwrap_or_else(|| measure_age_width(age))
}

fn meta_text(s: &str, color: Color) -> El {
    fade(text(s).font(SUB_META).color(color).shrink().min_w(0.0), SUB_META).dir(rune::Direction::Auto)
}
