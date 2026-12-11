//! `⌘⇧K › Side tabs`: live looks for the grouped side tabs' `Filter tabs` field and group
//! labels, to compare calmer options on real tabs. Every default draws today's look; non-default
//! picks persist like every other knob (`knobs::persist`).

use rune::{KeyEvent, oklch, oklcha};
use rune_knobs::Knob;

use super::*;
use super::super::sections::look as sections;

pub const FILTER_FIELD: Knob = Knob::choice("Filter field", &["Today", "Inline row", "Underline", "On demand", "Well"], 0)
    .about("How the Filter tabs field is drawn")
    .hints(&[
        "Filled box, grouping sliders inside",
        "Glyph and placeholder, no box, like Home",
        "Hairline under the text, no fill",
        "Hidden until typing or ⌘F in the tab list",
        "The composer's surface, rounder",
    ]);
pub const GROUPING_MENU: Knob = Knob::choice("Grouping menu", &["In field", "In menus"], 0)
    .about("Where the sliders grouping menu lives")
    .hints(&["Sliders button at the field's end", "Each group's ⋯ menu and right-click on the field"]);
pub const GROUP_LABELS: Knob = Knob::choice("Group labels", &["Today", "Mono", "Dot", "Muted tint", "Icon tint", "Left rule"], 0)
    .about("How each group's name is drawn")
    .hints(&[
        "Saturated tinted pill per group",
        "Plain neutral text, no colour",
        "Neutral text after a small colour dot",
        "Low-chroma pill, one lightness for all",
        "Low-chroma pill in the project icon's hue",
        "Neutral text on a thin coloured rule",
    ]);
pub const SIDE_TABS: rune_knobs::Group = rune_knobs::Group::new("Side tabs", "sidebar", &[
    FILTER_FIELD,
    GROUPING_MENU,
    GROUP_LABELS,
    sections::SECTION_END,
    sections::SELECTION_FILL,
    sections::SELECTION_SHAPE,
    sections::GROUP_BAR,
]);

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Field {
    Today,
    Inline,
    Underline,
    OnDemand,
    Well,
}

pub(super) fn field(s: &App) -> Field {
    match s.diag.knobs.get(&FILTER_FIELD).round() as i32 {
        1 => Field::Inline,
        2 => Field::Underline,
        3 => Field::OnDemand,
        4 => Field::Well,
        _ => Field::Today,
    }
}

/// The sliders sit at the field's end; otherwise grouping lives in each group's ⋯ menu and the
/// field's right-click menu (always so for a field that hides until needed).
pub(super) fn menu_in_field(s: &App) -> bool {
    field(s) != Field::OnDemand && s.diag.knobs.get(&GROUPING_MENU) < 0.5
}

/// The `Filter tabs` field in the picked look around `input`, with `tail` (clear, sliders) at its end.
pub(super) fn filter(s: &App, p: &Pal, input: El, tail: Vec<El>) -> El {
    let st = tg::state(s);
    let focused = st.filter.focused;
    let glass = |size: f32, c: Color| icon(&ic::MAGNIFYING_GLASS, size).color(c);
    let base = || row().key("tab-groups-filter").w_full().center_y().pr(4.0);
    let (field, top, bottom) = match field(s) {
        Field::Today => {
            let fill = if focused { p.layer2 } else { p.layer1 };
            (base().h(28.0).pl(8.0).gap(8.0).radius(6.0).fill(fill).hover(p.layer2).child(glass(16.0, p.icon_muted)), 10.0, 10.0)
        }
        // A fifth row under Home, Search sessions, Automations and New session (`action_row`).
        Field::Inline => {
            let fill = if focused { p.hover } else { Color::TRANSPARENT };
            (base().h(28.0).pl(8.0).gap(8.0).radius(6.0).fill(fill).hover(p.hover).child(glass(16.0, p.faint)), 3.0, 10.0)
        }
        Field::Underline => {
            let ink = if focused { p.q.border_strong } else { p.border_muted };
            let line = el().key("underline").pin(Some(8.0), None, Some(4.0), Some(0.0)).h(session_view::scroller::border_width(0.5)).fill(ink).a11y_hidden();
            (base().h(28.0).pl(8.0).gap(8.0).child(line).child(glass(16.0, p.icon_muted)), 8.0, 10.0)
        }
        Field::Well => {
            let well = base().h(30.0).pl(10.0).gap(8.0).radius(10.0).fill(opencode_ui::style::composer_fill(p)).elevate(p.raised);
            (well.child(glass(16.0, p.icon_muted)), 9.0, 10.0)
        }
        Field::OnDemand if !focused && st.filter.text.is_empty() => return collapsed(p),
        Field::OnDemand => {
            let fill = if focused { p.layer2 } else { p.layer1 };
            (base().h(24.0).pl(6.0).gap(6.0).radius(6.0).fill(fill).child(glass(14.0, p.icon_muted)), 6.0, 6.0)
        }
    };
    let mut field = field.child(input).children(tail);
    if !menu_in_field(s) {
        field = field.on_secondary_press(open_menu_at);
    }
    row().key("tab-groups-controls").w_full().mt(top).mb(bottom).child(field)
}

fn open_menu_at(s: &mut App, press: rune::PointerPress, tx: &mut Tx) {
    tx.instant();
    let (menu, at): (Menu, rune::PopupAnchor) = (super::grouping_menu(s), press.into());
    popup::open(s, menu, at, tx, super::pick_grouping);
}

/// On demand, closed: the 16 pt gap plain side tabs leave, a magnifier showing on hover.
fn collapsed(p: &Pal) -> El {
    let open = row()
        .key("tab-groups-filter-open")
        .role("button")
        .label_static(t!("tabs.groups.filter.placeholder"))
        .focusable(true)
        .pin(None, Some(0.0), Some(4.0), None)
        .size(16.0, 16.0)
        .center()
        .radius(4.0)
        .focus_inset(p)
        .hover(p.hover)
        .on_press(|s: &mut App, tx: &mut Tx| {
            tx.instant();
            open_filter(s, None);
        })
        .child(icon(&ic::MAGNIFYING_GLASS, 12.0).color(p.icon_muted));
    el().key("tab-groups-controls")
        .w_full()
        .h(16.0)
        .hover_group()
        .on_secondary_press(open_menu_at)
        .child(session_view::style::hover_reveal(open))
}

/// Opens the field (focusing it through its model), starting it with `typed` when given.
fn open_filter(s: &mut App, typed: Option<&str>) {
    let filter = &mut s.kernel.slots.get_mut(&tg::TAB_GROUPS).filter;
    if let Some(t) = typed {
        *filter = rune::TextEdit::new(t);
    }
    filter.focused = true;
}

/// On demand: ⌘F, or a typed character, while the tab list has focus opens the field.
pub(super) fn type_to_filter(s: &mut App, ev: &KeyEvent, tx: &mut Tx) -> bool {
    if tx.text_focused() {
        return false;
    }
    let m = ev.mods;
    let typed = match &ev.key {
        Key::Text(t) if !m.cmd && !m.ctrl && !m.alt && !t.trim().is_empty() && !t.chars().any(char::is_control) => Some(t.clone()),
        _ if ev.is_command('f') && !m.shift && !m.alt => None,
        _ => return false,
    };
    tx.instant();
    open_filter(s, typed.as_deref());
    true
}

/// Today's group colours (`tab-groups.css`): the label pill's fill, ink and border, and the rail.
pub(super) struct Tint {
    pub(super) bg: Color,
    pub(super) fg: Color,
    pub(super) border: Color,
    pub(super) rail: Color,
}

pub(super) fn tint(c: Hue, dark: bool) -> Tint {
    let (h, bd, fd, bl, fl) = match c {
        Hue::Blue => (254.0, 0.056, 0.068, 0.032, 0.105),
        Hue::Cyan => (206.0, 0.046, 0.06, 0.028, 0.092),
        Hue::Green => (158.0, 0.044, 0.058, 0.028, 0.095),
        Hue::Orange => (56.0, 0.045, 0.062, 0.03, 0.1),
        Hue::Purple => (292.0, 0.056, 0.068, 0.032, 0.105),
        Hue::Pink => (350.0, 0.05, 0.064, 0.03, 0.102),
        Hue::Gray if dark => {
            return Tint {
                bg: oklch(0.248, 0.006, 260.0),
                fg: oklch(0.855, 0.008, 260.0),
                border: oklcha(0.35, 0.008, 260.0, 0.5),
                rail: oklcha(0.64, 0.01, 260.0, 0.78),
            };
        }
        Hue::Gray => {
            return Tint {
                bg: oklch(0.942, 0.004, 260.0),
                fg: oklch(0.39, 0.008, 260.0),
                border: oklcha(0.865, 0.006, 260.0, 0.72),
                rail: oklcha(0.54, 0.01, 260.0, 0.78),
            };
        }
    };
    if dark {
        Tint {
            bg: oklch(0.252, bd, h),
            fg: oklch(0.875, fd, h),
            border: oklcha(0.36, bd * 1.3, h, 0.5),
            rail: oklcha(0.65, fd * 1.45, h, 0.78),
        }
    } else {
        Tint {
            bg: oklch(0.942, bl, h),
            fg: oklch(0.39, fl, h),
            border: oklcha(0.865, bl * 1.55, h, 0.72),
            rail: oklcha(0.55, fl, h, 0.78),
        }
    }
}

pub(super) fn color_label(c: Hue) -> &'static str {
    match c {
        Hue::Blue => t!("tabs.groups.color.blue"),
        Hue::Green => t!("tabs.groups.color.green"),
        Hue::Orange => t!("tabs.groups.color.orange"),
        Hue::Purple => t!("tabs.groups.color.purple"),
        Hue::Pink => t!("tabs.groups.color.pink"),
        Hue::Cyan => t!("tabs.groups.color.cyan"),
        Hue::Gray => t!("tabs.groups.color.gray"),
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Labels {
    Today,
    Mono,
    Dot,
    Muted,
    Icon,
    Rule,
}

fn labels(s: &App) -> Labels {
    match s.diag.knobs.get(&GROUP_LABELS).round() as i32 {
        1 => Labels::Mono,
        2 => Labels::Dot,
        3 => Labels::Muted,
        4 => Labels::Icon,
        5 => Labels::Rule,
        _ => Labels::Today,
    }
}

/// How a group's name and its rows' rail draw: a pill (fill, border), a dot or a rule before
/// neutral text, or plain text.
pub(super) struct Label {
    chip: Option<(Color, Color)>,
    dot: Option<Color>,
    rule: Option<Color>,
    pub(super) fg: Color,
    pub(super) rail: Color,
}

/// The OKLCH hue `tint` gives each group colour; gray has none.
fn hue(c: Hue) -> Option<f32> {
    match c {
        Hue::Blue => Some(254.0),
        Hue::Cyan => Some(206.0),
        Hue::Green => Some(158.0),
        Hue::Orange => Some(56.0),
        Hue::Purple => Some(292.0),
        Hue::Pink => Some(350.0),
        Hue::Gray => None,
    }
}

/// The hue of the project icon on the group's first tab.
fn icon_hue(s: &App, g: &Group) -> Option<f32> {
    let tab = g.all.iter().find_map(|&i| s.tabs.get(i))?;
    let project = crate::view::tab_strip::face(s, tab).project?;
    s.appearance_state.icons.hue(project)
}

/// A low-chroma pill at one lightness for every hue (neutral without one): fill, ink, rail.
fn calm(h: Option<f32>, dark: bool) -> (Color, Color, Color) {
    let (c, h) = h.map_or((0.0, 260.0), |h| (1.0, h));
    if dark {
        (oklch(0.255, 0.016 * c, h), oklch(0.8, 0.04 * c, h), oklcha(0.6, 0.05 * c, h, 0.7))
    } else {
        (oklch(0.945, 0.014 * c, h), oklch(0.44, 0.045 * c, h), oklcha(0.64, 0.05 * c, h, 0.7))
    }
}

pub(super) fn label(s: &App, p: &Pal, g: &Group) -> Label {
    let (dark, h) = (p.dark, hue(g.color));
    let plain = |fg: Color, rail: Color| Label { chip: None, dot: None, rule: None, fg, rail };
    let pill = |(bg, fg, rail): (Color, Color, Color)| Label { chip: Some((bg, Color::TRANSPARENT)), dot: None, rule: None, fg, rail };
    let accent = |l_dark: f32, l_light: f32| oklch(if dark { l_dark } else { l_light }, if h.is_some() { 0.1 } else { 0.0 }, h.unwrap_or(260.0));
    match labels(s) {
        Labels::Today => {
            let t = tint(g.color, dark);
            Label { chip: Some((t.bg, t.border)), dot: None, rule: None, fg: t.fg, rail: t.rail }
        }
        Labels::Mono => plain(p.muted, calm(None, dark).2),
        Labels::Dot => {
            let dot = accent(0.7, 0.62);
            Label { dot: Some(dot), ..plain(p.muted, dot.alpha(0.45)) }
        }
        Labels::Muted => pill(calm(h, dark)),
        Labels::Icon => pill(calm(icon_hue(s, g), dark)),
        Labels::Rule => {
            let rule = accent(0.66, 0.6);
            Label { rule: Some(rule), ..plain(p.muted, rule) }
        }
    }
}

/// The group's name in its label: `label_el` in a pill, after a dot, or as plain text lined up
/// with the rail (8 pt in) or, beside a rule, with the rows' badges.
pub(super) fn chip(l: &Label, label_el: El) -> El {
    let base = row().key("chip").h(20.0).center_y().shrink().min_w(0.0);
    match (l.chip, l.dot, l.rule) {
        (Some((bg, border)), _, _) => base.px(7.5).radius(5.0).fill(bg).border(1.0, border).child(label_el),
        // Centred on the rail below (8 pt in, 1.5 wide).
        (None, Some(dot), _) => base.pl(5.75).gap(6.0).child(el().key("dot").size(6.0, 6.0).radius(3.0).fill(dot).a11y_hidden()).child(label_el),
        (None, None, Some(_)) => base.pl(16.0).child(label_el),
        (None, None, None) => base.pl(8.0).child(label_el),
    }
}

/// `Left rule`: the rail drawn up through the header, joining the rows' rail when they show
/// (their rail starts 3 pt into the rows, 2 pt below the header).
pub(super) fn rule(l: &Label, joins: bool) -> Option<El> {
    let color = l.rule?;
    Some(el().key("rule").pin(Some(8.0), Some(5.0), None, Some(if joins { -5.0 } else { 5.0 })).w(1.5).radius(1.0).fill(color).a11y_hidden())
}

/// A red drop on a dark tile and a blue chosen colour, so `Icon tint` has hues to take.
#[cfg(not(target_arch = "wasm32"))]
const DROP: &str = "data:image/svg+xml;utf8,<svg xmlns='http://www.w3.org/2000/svg' viewBox='0 0 64 64'><rect width='64' height='64' fill='%23201a1c'/><path d='M32 11C32 11 17 29 17 39.5a15 15 0 0 0 30 0C47 29 32 11 32 11Z' fill='%23e5484d'/></svg>";
#[cfg(not(target_arch = "wasm32"))]
const LEAF: &str = "data:image/svg+xml;utf8,<svg xmlns='http://www.w3.org/2000/svg' viewBox='0 0 64 64'><rect width='64' height='64' fill='%23153a2a'/><path d='M16 44C16 24 30 14 50 14C50 34 38 48 18 48Z' fill='%2346a758'/></svg>";

/// Project-grouped side tabs long enough to scroll: every root session open, two projects with
/// image icons and one with a chosen colour (`Side tabs` knobs, edge fades).
#[cfg(not(target_arch = "wasm32"))]
fn many(s: &mut App) {
    crate::scenes::open_scene(s);
    s.finish_stream();
    crate::scenes::side_tabs(s);
    s.settings.sidebar_organize = crate::settings::Organize::List;
    s.settings.tab_groups = Some(true);
    for p in &mut s.projects {
        match opencode_kit::path::basename(&p.directory) {
            "lumen" => p.icon.override_url = DROP.into(),
            "tidepool" => p.icon.override_url = LEAF.into(),
            "quill" => p.icon.color = "blue".into(),
            _ => {}
        }
    }
    let extra: Vec<_> = s
        .sessions
        .iter()
        .filter(|i| i.parent.is_none() && !s.tabs.iter().any(|t| t.id == i.id))
        .map(|i| crate::tabs::Tab::session(i.id.clone(), i.title.clone(), i.directory.clone()))
        .collect();
    s.tabs.extend(extra);
    tg::set_mode(s, Mode::Project);
}

#[cfg(not(target_arch = "wasm32"))]
rune_register::register!(crate::scenes::SCENE_LIST: crate::scenes::Scene = [
    ("sidebar-tab-groups-many", many),
    // The same, filtering for "toolchain" with the field focused (an open `On demand` field).
    ("sidebar-tab-groups-filtering", |s| {
        many(s);
        let filter = &mut s.kernel.slots.get_mut(&tg::TAB_GROUPS).filter;
        *filter = rune::TextEdit::new("toolchain");
        filter.focused = true;
    }),
]);
