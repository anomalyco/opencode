//! Settled styling for side tab sections (#2707): 18 pt spacing between sections, faint neutral
//! wash and strong hairline ring on picked tab pills, and fixture scenes for adjacent sections and
//! multi-picked tabs.

use super::*;
use crate::shell::navigation::row::{Design, Shown};
use crate::tabs::sections as sec;
use crate::tabs::sections::model::{Lines, SectionStyle};

/// Settled section style: 18 pt clear spacing around quiet section headers, and rows one or two lines
/// tall as Show on row asks (Recent's designs, `navigation/row/design.rs`).
pub(crate) fn section_style(s: &App) -> SectionStyle {
    let shown = shown(s);
    let lines = |under_project, under_server| {
        if Design::of(shown, under_project, under_server).two_line() { Lines::Two } else { Lines::One }
    };
    SectionStyle { loose: lines(false, false), grouped: lines(true, true), projectless: lines(true, false) }
}

/// A tab's project-group context. The projectless group's header cannot name a server, so its
/// rows keep their server label.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) enum Group {
    #[default]
    None,
    Project,
    Projectless,
}

impl Group {
    pub fn from_section(id: &str) -> Self {
        if id == sec::model::GROUP {
            Self::Projectless
        } else if sec::model::is_group(id) {
            Self::Project
        } else {
            Self::None
        }
    }

    /// Under a project header, whose avatar and title replace the row's own.
    pub fn bare(self) -> bool { self != Self::None }

    /// The header accounts for the server, so the row leaves its server label off.
    pub fn under_server(self) -> bool { self == Self::Project }
}

/// What the Show on row menu turns on, Server only while more than one server is connected.
pub(super) fn shown(s: &App) -> Shown {
    Shown::of(&s.settings.new_navigation, crate::servers::registry::visible(s).len())
}

/// Where a row stands in the list: `over` flies above the others (its section was just made);
/// `hidden` hides the in-list slot while the `SURFACE_POPOVER` drag/settle overlay draws it;
/// `bare` drops the project avatar under a project group's header, which already names it;
/// `moved`: it was in another section (or out of one) when the list last drew, outside a drag.
#[derive(Clone, Copy, Default)]
pub(super) struct Place {
    pub over: bool,
    pub hidden: bool,
    pub bare: bool,
    /// The group header names the row's server, so the row leaves it off.
    pub under_server: bool,
    pub moved: bool,
}

/// A picked tab's neutral wash colour.
pub(super) fn pick_fill(p: &Pal) -> Color {
    p.text.alpha(if p.dark { 0.045 } else { 0.032 })
}

/// The ring on a picked pill: today's strong hairline.
pub(super) fn pill_ring(p: &Pal, picked: bool) -> Color {
    if !picked {
        Color::TRANSPARENT
    } else if p.forced {
        p.text
    } else {
        p.q.border_strong
    }
}

/// The wash behind a row's content.
pub(super) fn wash(color: Color) -> El {
    el().key("wash")
        .pin(Some(0.0), Some(0.0), Some(0.0), Some(0.0))
        .radius(6.0)
        .fill(color)
        .motion(Spring::NONE)
        .a11y_hidden()
}

/// Wraps a section tab pill (`role="tab"`) and its pinned trailing controls (`tail`, `acts`) as
/// siblings inside a presentational hover-group box so close/action buttons never nest inside
/// `role="tab"` while preserving exact geometry, fill, hover overlay, and focus-within reveal.
pub(super) fn tab_body(
    p: &Pal,
    row_h: f32,
    hover_bg: Color,
    tab: El,
    tail: Option<El>,
    acts: Option<El>,
) -> El {
    el().key("body")
        .role("none")
        .w_full()
        .h(row_h)
        .radius(6.0)
        .fill(p.bg_deep)
        .hover(hover_bg)
        .hover_group_focus()
        .child(tab)
        .children(tail)
        .children(acts)
}

/// Places a row's [`tab_body`] inside its keyed, transition- and `matched`-wired slot, leaving
/// `REACH` padding and any outer `marked_slot` muted-bell indicator outside the body wrapper.
pub(super) fn tab_slot(
    slot_key: &str,
    uid: &str,
    row_h: f32,
    place: Place,
    reduced_motion: bool,
    virtual_band: bool,
    body: El,
) -> El {
    let slot = super::apply_row_transition(
        el().key(slot_key).w_full().h(row_h + super::REACH * 2.0).py(super::REACH).motion(super::GLIDE),
        reduced_motion,
        virtual_band,
    );
    // A layout switch flies a tab between the titlebar's strip and the sidebar. A tab that just
    // moved within the list (into or out of a section) has no partner to fly from: it fades out
    // where it was and in where it lands (`row_motion`).
    let slot = if !place.moved {
        opencode_ui::virtual_key::with_stack_key_parts(&[crate::view::tab_strip::MATCHED, "-", uid], |k| slot.matched(k))
    } else {
        slot
    };
    slot.child(body)
}

/// Two adjacent sections over loose tabs, and with `picks`, four of the loose tabs picked.
#[cfg(not(target_arch = "wasm32"))]
fn sections_scene(s: &mut App, picks: bool) {
    crate::scenes::open_scene(s);
    s.finish_stream();
    crate::scenes::side_tabs(s);
    let tabs: Vec<_> = s.sessions.iter().filter(|i| i.parent.is_none()).take(12).map(|i| crate::tabs::Tab::session(i.id.clone(), i.title.clone(), i.directory.clone())).collect();
    *s.tabs = tabs;
    if let Some(t) = s.tabs.first() {
        *s.route = Route::here(t.id.clone());
    }
    let uid = |s: &App, i: usize| s.tabs.get(i).map(crate::tabs::Tab::uid).unwrap_or_default();
    let (lumen, harbor) = (vec![uid(s, 1), uid(s, 2)], vec![uid(s, 3), uid(s, 4)]);
    let picked = [5, 6, 7, 9].map(|i| uid(s, i));
    let st = sec::state_mut(s);
    st.doc.sections = vec![
        crate::tabs::sections::Section { id: "scene-lumen".into(), name: "Lumen".into(), collapsed: false, members: lumen },
        crate::tabs::sections::Section { id: "scene-harbor".into(), name: "Harbor".into(), collapsed: false, members: harbor },
    ];
    st.selection = crate::tabs::sections::select::Selection::Empty;
    if picks {
        for u in &picked {
            st.selection.step(crate::tabs::sections::select::Event::Toggle(u));
        }
    }
}

#[cfg(not(target_arch = "wasm32"))]
rune_register::register!(crate::scenes::SCENE_LIST: crate::scenes::Scene = [
    ("sidebar-sections-ends", |s| sections_scene(s, false)),
    ("sidebar-sections-picked", |s| sections_scene(s, true)),
]);
