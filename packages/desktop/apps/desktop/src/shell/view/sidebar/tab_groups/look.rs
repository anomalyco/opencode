//! Settled grouped side tabs chrome: the `Filter tabs` field, group pill colours and rails, and
//! fixture scenes for long grouped lists and active filtering.

use rune::{oklch, oklcha};

use super::*;

/// The `Filter tabs` field around `input`, with `tail` (clear, sliders) at its end.
pub(super) fn filter(s: &App, p: &Pal, input: El, tail: Vec<El>) -> El {
    let fill = if tg::state(s).filter.focused { p.layer2 } else { p.layer1 };
    let field = row()
        .key("tab-groups-filter")
        .w_full()
        .h(28.0)
        .pl(8.0)
        .pr(4.0)
        .gap(8.0)
        .center_y()
        .radius(6.0)
        .fill(fill)
        .hover(p.layer2)
        .child(icon(&ic::MAGNIFYING_GLASS, 16.0).color(p.icon_muted))
        .child(input)
        .children(tail);
    row().key("tab-groups-controls").w_full().mt(10.0).mb(10.0).child(field)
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

/// How a group's name and its rows' rail draw: today's coloured pill and rail.
pub(super) struct Label {
    chip: (Color, Color),
    pub(super) fg: Color,
    pub(super) rail: Color,
}

pub(super) fn label(_s: &App, p: &Pal, g: &Group) -> Label {
    let t = tint(g.color, p.dark);
    Label { chip: (t.bg, t.border), fg: t.fg, rail: t.rail }
}

/// The group's name in its tinted pill.
pub(super) fn chip(l: &Label, label_el: El) -> El {
    let (bg, border) = l.chip;
    row().key("chip").h(20.0).center_y().shrink().min_w(0.0).px(7.5).radius(5.0).fill(bg).border(1.0, border).child(label_el)
}

/// A red drop on a dark tile, for the stories' image icons.
#[cfg(not(target_arch = "wasm32"))]
const DROP: &str = "data:image/svg+xml;utf8,<svg xmlns='http://www.w3.org/2000/svg' viewBox='0 0 64 64'><rect width='64' height='64' fill='%23201a1c'/><path d='M32 11C32 11 17 29 17 39.5a15 15 0 0 0 30 0C47 29 32 11 32 11Z' fill='%23e5484d'/></svg>";
#[cfg(not(target_arch = "wasm32"))]
const LEAF: &str = "data:image/svg+xml;utf8,<svg xmlns='http://www.w3.org/2000/svg' viewBox='0 0 64 64'><rect width='64' height='64' fill='%23153a2a'/><path d='M16 44C16 24 30 14 50 14C50 34 38 48 18 48Z' fill='%2346a758'/></svg>";

/// Project-grouped side tabs long enough to scroll: every root session open, two projects with
/// image icons and one with a chosen colour.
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
    // The same, filtering for "toolchain" with the field focused.
    ("sidebar-tab-groups-filtering", |s| {
        many(s);
        let filter = &mut s.kernel.slots.get_mut(&tg::TAB_GROUPS).filter;
        *filter = rune::TextEdit::new("toolchain");
        filter.focused = true;
    }),
]);
