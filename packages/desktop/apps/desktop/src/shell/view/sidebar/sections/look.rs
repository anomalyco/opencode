//! `⌘⇧K › Side tabs` looks for Sidebar sections: what ends a section, and how picked tabs and the
//! Group bar draw. Every default draws today's look (#2707); non-default picks persist like every
//! other knob (`knobs::persist`).

use rune_knobs::Knob;

use super::*;
use crate::tabs::sections::model::SectionEnd;

pub const SECTION_END: Knob = Knob::choice("Section end", &["Spacing only", "Divider", "Divider + even spacing", "Label only"], 0)
    .about("What separates a section from what follows")
    .hints(&[
        "12 pt clear below, as above",
        "A hairline centred in the 12 pt",
        "A hairline with 12 pt each side",
        "No gap; labels alone separate",
    ]);
pub const SELECTION_FILL: Knob = Knob::choice("Selection fill", &["Today", "Neutral faint", "Neutral + hairline", "Accent tint", "Left tick"], 0)
    .about("How a picked tab is marked")
    .hints(&[
        "Faint neutral wash and a strong hairline",
        "A slightly firmer wash, no ring",
        "Faint wash and a soft hairline",
        "A low-chroma accent wash",
        "No fill, a short tick at the start",
    ]);
pub const SELECTION_SHAPE: Knob = Knob::choice("Selection shape", &["Pills", "Merged runs", "Flush rows"], 0)
    .about("How neighbouring picked tabs join")
    .hints(&["Each picked tab its own pill", "Adjacent picks share one rounded block", "Square rows that meet edge to edge"]);
pub const GROUP_BAR: Knob = Knob::choice("Group bar", &["Today", "Compact chip", "Inline"], 0)
    .about("Where the Group selection bar sits")
    .hints(&["Full-width bar at the sidebar's foot", "A small chip at the foot's end", "A chip just above the first pick"]);

/// This frame's section end (`⌘⇧K › Side tabs › Section end`).
pub(crate) fn section_end(s: &App) -> SectionEnd {
    match s.diag.knobs.get(&SECTION_END).round() as i32 {
        1 => SectionEnd::Divider,
        2 => SectionEnd::EvenDivider,
        3 => SectionEnd::LabelOnly,
        _ => SectionEnd::Spacing,
    }
}

/// The hairline ending a section, `below` points under the block's bottom (its centre).
pub(super) fn end_line(p: &Pal, below: f32, shift: f32, dissolving: bool) -> El {
    el().key("end-line")
        .pin(Some(8.0), None, Some(8.0), Some(-below - 0.5))
        .h(1.0)
        .fill(p.border_muted)
        .motion(super::GLIDE)
        .offset(0.0, shift)
        .opacity(if dissolving { 0.0 } else { 1.0 })
        .a11y_hidden()
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Fill {
    Today,
    Faint,
    Hairline,
    Accent,
    Tick,
}

fn fill(s: &App) -> Fill {
    match s.diag.knobs.get(&SELECTION_FILL).round() as i32 {
        1 => Fill::Faint,
        2 => Fill::Hairline,
        3 => Fill::Accent,
        4 => Fill::Tick,
        _ => Fill::Today,
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Shape {
    Pills,
    Merged,
    Flush,
}

fn shape(s: &App) -> Shape {
    match s.diag.knobs.get(&SELECTION_SHAPE).round() as i32 {
        1 => Shape::Merged,
        2 => Shape::Flush,
        _ => Shape::Pills,
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Bar {
    Today,
    Compact,
    Inline,
}

pub(super) fn bar(s: &App) -> Bar {
    match s.diag.knobs.get(&GROUP_BAR).round() as i32 {
        1 => Bar::Compact,
        2 => Bar::Inline,
        _ => Bar::Today,
    }
}

/// Where a row stands in the list: `over` flies above the others (its section was just made);
/// `hidden` hides the in-list slot while the `SURFACE_POPOVER` drag/settle overlay draws it;
/// `joins` says whether the tabs right above and below it, in the same run, are picked too.
#[derive(Clone, Copy, Default)]
pub(super) struct Place {
    pub over: bool,
    pub hidden: bool,
    pub joins: (bool, bool),
}

/// Each picked tab's neighbours in its run (loose tabs, or an open section's rows), by tab index.
pub(super) fn joins(s: &App, entries: &[sec::Entry]) -> std::collections::HashMap<usize, (bool, bool)> {
    let st = sec::state(s);
    let mut out = std::collections::HashMap::new();
    if shape(s) == Shape::Pills || st.drag.is_active() || st.selection.len() < 2 {
        return out;
    }
    let mut step = |prev: &mut Option<usize>, i: usize| {
        if s.tabs.get(i).is_some_and(|t| st.selection.contains(&t.uid())) {
            if let Some(p) = *prev
                && let Some(above) = out.get_mut(&p)
            {
                above.1 = true;
            }
            out.insert(i, (prev.is_some(), false));
            *prev = Some(i);
        } else {
            *prev = None;
        }
    };
    let mut loose = None;
    for e in entries {
        match e {
            Entry::Tab(i) => step(&mut loose, *i),
            Entry::Section(section, tabs) => {
                loose = None;
                if !section.collapsed {
                    let mut inner = None;
                    for &i in tabs {
                        step(&mut inner, i);
                    }
                }
            }
        }
    }
    out
}

/// A picked tab's wash colour (`Left tick` has none).
pub(super) fn pick_fill(s: &App, p: &Pal) -> Color {
    match fill(s) {
        Fill::Today | Fill::Hairline => p.text.alpha(if p.dark { 0.045 } else { 0.032 }),
        Fill::Faint => p.text.alpha(if p.dark { 0.07 } else { 0.05 }),
        Fill::Accent => p.accent.alpha(if p.dark { 0.14 } else { 0.1 }),
        Fill::Tick => Color::TRANSPARENT,
    }
}

/// The ring on a picked pill itself: today's strong hairline, drawn there only for `Pills`.
pub(super) fn pill_ring(s: &App, p: &Pal, picked: bool) -> Color {
    let ring = if p.forced { p.text } else { p.q.border_strong };
    match (picked, fill(s), shape(s)) {
        (true, Fill::Today, Shape::Pills) => ring,
        (true, Fill::Hairline, Shape::Pills) => p.border,
        _ => Color::TRANSPARENT,
    }
}

/// The wash behind a row's content: a pill, or for joined shapes a piece of one block reaching
/// over the 3 pt between picked neighbours, its ring drawn only round the block's outside.
pub(super) fn wash(s: &App, p: &Pal, color: Color, picked: bool, place: Place) -> El {
    let shape = shape(s);
    let (above, below) = if picked && shape != Shape::Pills { place.joins } else { (false, false) };
    let reach = |j: bool| Some(if j { -super::REACH } else { 0.0 });
    let r = if picked && shape == Shape::Flush { 0.0 } else { 6.0 };
    let (top, bottom) = (if above { 0.0 } else { r }, if below { 0.0 } else { r });
    let mut w = el().key("wash").pin(Some(0.0), reach(above), Some(0.0), reach(below)).corners([top, top, bottom, bottom]).fill(color).motion(Spring::NONE).a11y_hidden();
    let ring = match fill(s) {
        Fill::Today if p.forced => p.text,
        Fill::Today => p.q.border_strong,
        Fill::Hairline => p.border,
        _ => Color::TRANSPARENT,
    };
    if picked && shape != Shape::Pills && ring.a > 0.0 {
        let hair = 0.5;
        w = w.border_sides([if above { 0.0 } else { hair }, hair, if below { 0.0 } else { hair }, hair], ring);
    }
    w
}

/// `Left tick`: a short bar at a picked pill's start.
pub(super) fn tick(s: &App, p: &Pal, picked: bool) -> Option<El> {
    (picked && fill(s) == Fill::Tick).then(|| el().key("tick").pin(Some(2.0), Some(7.0), None, Some(7.0)).w(2.0).radius(1.0).fill(p.icon).a11y_hidden())
}

/// Two adjacent sections over loose tabs (`Section end`), and with `picks`, four of the loose
/// tabs picked: a run of three and one apart (`Selection fill`, `Selection shape`, `Group bar`).
fn sections_scene(s: &mut App, picks: bool) {
    crate::scenes::open_scene(s);
    s.finish_stream();
    crate::scenes::side_tabs(s);
    s.settings.sidebar_organize = crate::settings::Organize::List;
    s.settings.tab_groups = Some(false);
    s.settings.sidebar_sections = Some(true);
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

rune_register::register!(crate::scenes::SCENE_LIST: crate::scenes::Scene = [
    ("sidebar-sections-ends", |s| sections_scene(s, false)),
    ("sidebar-sections-picked", |s| sections_scene(s, true)),
]);
