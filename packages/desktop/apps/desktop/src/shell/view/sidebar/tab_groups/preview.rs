//! Floating shell overlay preview for dragged tabs and groups (`SURFACE_POPOVER`):
//! renders outside `tab-groups-scroll` and its 16 pt edge fades so a dragged tab or group
//! never clips or dims against the scroll viewport boundaries.

use rune_kit::shell::TabItemStatus;

use super::*;
use crate::tabs::groups::{self as tg, Group, Kind, drag};

/// Whether the grouped side-tabs surface is onscreen (story stage, docked open, or hover-peek open).
pub(super) fn surface_open(s: &App) -> bool {
    tg::on(s)
        && !s.window.is_settings()
        && (s.fixture_run.stage.is_some() || *s.sidebar_open || s.peek_state().open())
}

fn list_box(s: &App, cx: Option<&Cx<App>>) -> Option<[f32; 4]> {
    cx.and_then(|cx| cx.window_layout("tab-groups"))
        .filter(|r| r[2] > 0.0)
        .or_else(|| {
            s.kernel
                .slots
                .untracked(&tg::LAYOUT)
                .rects
                .borrow()
                .get("list")
                .copied()
                .filter(|r| r[2] > 0.0)
        })
}

/// True when the `SURFACE_POPOVER` overlay can resolve `tab-groups` geometry and take over drawing.
pub(super) fn has_overlay_box(s: &App) -> bool {
    surface_open(s) && list_box(s, None).is_some()
}

pub(crate) fn overlay(s: &App, cx: &mut Cx<App>) -> Vec<El> {
    let drag::State::Dragging(active) = &tg::state(s).drag else {
        return Vec::new();
    };
    if !surface_open(s) {
        return Vec::new();
    }
    let Some([list_x, list_y, list_w, _]) = list_box(s, Some(cx)) else {
        return Vec::new();
    };
    let items = tg::metas(s);
    let Some(groups) = tg::groups(s, &items) else {
        return Vec::new();
    };
    let [zx, zy, _, _] = cx.layout("zoomed").unwrap_or([0.0; 4]);
    let (x, origin_y) = (list_x - zx, list_y - zy);
    let p = &pal(s.dark(cx));
    let shortcuts = crate::tabs::strip_motion::without_closing(s, tg::visible_uids_from(s, &groups));
    let show_hints = crate::tab_hints::shown(s);
    let rtl = opencode_i18n::direction() == opencode_i18n::Direction::Rtl;

    let ghost = match &active.source {
        drag::Source::Tab { tab_key, .. } => {
            let Some((group_key, top)) = active.geometry.rows.iter().find_map(|r| match r {
                drag::StripRow::Tab { tab_key: k, group_key, top, .. } if k == tab_key => {
                    Some((group_key.as_deref(), *top))
                }
                _ => None,
            }) else {
                return Vec::new();
            };
            let Some(tab) = s.tabs.iter().find(|t| tg::tab_key(t) == *tab_key) else {
                return Vec::new();
            };
            let grouped = group_key.is_some();
            let w = if grouped { (list_w - 16.0).max(0.0) } else { list_w };
            let base_x = if grouped && !rtl { x + 16.0 } else { x };
            let shift_x = match active.shifts.lane_shift {
                Some(drag::LaneShift::In) => if rtl { -16.0 } else { 16.0 },
                Some(drag::LaneShift::Out) => if rtl { 16.0 } else { -16.0 },
                None => 0.0,
            };
            let card = preview_tab(s, p, tab, &shortcuts, show_hints, true);
            el().key(format!("tg-preview-tab-{}", tab.uid()))
                .absolute(base_x, 0.0)
                .unmirrored()
                .w(w)
                .h(28.0)
                .opacity(0.95)
                .opacity_motion(Spring::NONE)
                .offset(shift_x, origin_y + top + active.offset_y)
                .offset_motion(rune::Anim::INSTANT)
                .motion_intent(rune::MotionIntent::CUT)
                .inert()
                .a11y_hidden()
                .raise()
                .child(card)
        }
        drag::Source::Group { group_key } => {
            let Some(top) = active.geometry.blocks.iter().find_map(|b| match b {
                drag::Block::Group { key, top, .. } if key == group_key => Some(*top),
                _ => None,
            }) else {
                return Vec::new();
            };
            let Some(g) = groups.iter().find(|g| g.key == *group_key) else {
                return Vec::new();
            };
            let card = preview_group(s, p, g, &shortcuts, show_hints);
            card.key(format!("tg-preview-sec-{}", g.key))
                .absolute(x, 0.0)
                .unmirrored()
                .w(list_w)
                .opacity(0.95)
                .opacity_motion(Spring::NONE)
                .offset(0.0, origin_y + top + active.offset_y)
                .offset_motion(rune::Anim::INSTANT)
                .motion_intent(rune::MotionIntent::CUT)
                .inert()
                .a11y_hidden()
                .raise()
        }
    };
    vec![
        el().key("tg-drag-layer")
            .pin(Some(0.0), Some(0.0), Some(0.0), Some(0.0))
            .inert()
            .a11y_hidden()
            .raise()
            .child(ghost),
    ]
}

fn preview_tab(
    s: &App,
    p: &Pal,
    t: &crate::tabs::Tab,
    nav_order: &[String],
    show_hints: bool,
    lifted: bool,
) -> El {
    let uid = t.uid();
    let draft = t.is_draft();
    let face = crate::view::tab_strip::face(s, t);
    let active = !s.settings_open() && s.current_tab().as_deref() == Some(uid.as_str());
    let mark = crate::view::tab_strip::status(s, t);
    let muted = !draft
        && crate::session_menu::preferences::muted(&t.server, &t.id)
        && mark != Some(TabItemStatus::Busy);
    let shortcut = nav_order.iter().take(9).position(|u| u == &uid).map(|i| i + 1);
    let avatar = match (draft, shortcut) {
        (true, Some(n)) => crate::view::tab_strip::draft_avatar(p, active, n, show_hints),
        (true, None) => icon(&crate::view::tab_strip::DRAFT_PENCIL, 16.0)
            .color(if active { p.icon } else { p.icon_muted }),
        (false, _) => crate::icons::tab_badge(
            s,
            p,
            face.project,
            &project_or_dir(face.project, face.dir),
            shortcut,
            show_hints,
        ),
    };
    let status_el = if muted {
        Some(super::super::pins::muted_mark(p))
    } else {
        match mark {
            Some(m @ (TabItemStatus::Busy | TabItemStatus::Attention)) => {
                Some(super::super::sections::status_mark(p, m))
            }
            Some(m @ (TabItemStatus::Unread | TabItemStatus::Failed)) if !active => {
                Some(super::super::sections::status_mark(p, m))
            }
            _ => None,
        }
    };
    let highlighted = active || super::super::selection::is_selected(s, &format!("tab:{uid}"));
    let ink = if highlighted || (!muted && mark.is_some()) { p.text } else { p.muted };
    let label = text(face.title)
        .font(UI)
        .color(ink)
        .grow(1.0)
        .shrink()
        .a11y_hidden()
        .dir(rune::Direction::Auto);
    let title_el = if status_el.is_some() {
        row()
            .key("title")
            .grow(1.0)
            .shrink()
            .min_w(0.0)
            .h(28.0)
            .center_y()
            .mr(24.0)
            .clip_fade_x_linear(0.0, 16.0)
            .child(label.truncate_fade_width(0.0).mr(-24.0))
    } else {
        row()
            .key("title")
            .grow(1.0)
            .shrink()
            .min_w(0.0)
            .h(28.0)
            .center_y()
            .child(label.truncate_fade_width(16.0 / UI.size))
    };
    let tail = status_el.map(|m| {
        row()
            .key("tail")
            .pin(None, Some(4.0), Some(4.0), None)
            .size(20.0, 20.0)
            .center()
            .a11y_hidden()
            .child(m)
    });
    let fill = if lifted || highlighted { p.pressed } else { p.bg_deep };
    let mut pill = row()
        .w_full()
        .h(28.0)
        .px(8.0)
        .gap(8.0)
        .center_y()
        .radius(6.0)
        .fill(fill)
        .transition(rune::Transition::none())
        .motion(Spring::NONE)
        .child(el().size(16.0, 16.0).center().child(avatar))
        .child(title_el)
        .children(tail);
    if lifted {
        pill = pill.elevate(p.floating);
    }
    pill
}

fn preview_group(
    s: &App,
    p: &Pal,
    g: &Group,
    nav_order: &[String],
    show_hints: bool,
) -> El {
    let look = super::look::label(s, p, g);
    let label_el = text(g.name.clone())
        .font(super::CHIP)
        .color(look.fg)
        .shrink()
        .truncate()
        .dir(rune::Direction::Auto);
    let chip = super::look::chip(&look, label_el);
    let count = g.all.len();
    let collapsed = g.collapsed;
    let chevron = icon(&ic::CHEVRON_DOWN, 16.0)
        .key("chevron")
        .color(p.icon_muted)
        .icon_rotation(if collapsed { -std::f32::consts::FRAC_PI_2 } else { 0.0 })
        .mirror_in_rtl();
    let mut toggle = row()
        .key("toggle")
        .grow(1.0)
        .shrink()
        .min_w(0.0)
        .h_full()
        .gap(6.0)
        .center_y()
        .child(chip);
    if collapsed && count > 0 {
        toggle = toggle.child(text(count.to_string()).key("count").font(super::COUNT).color(p.faint));
    }
    toggle = toggle.child(spacer()).child(if collapsed { chevron } else { chevron.opacity(0.0) });
    let head = row()
        .key("head")
        .w_full()
        .h(26.0)
        .pr(4.0)
        .gap(6.0)
        .center_y()
        .radius(6.0)
        .fill(p.bg_deep)
        .elevate(p.floating)
        .children(super::look::rule(&look, !g.collapsed && !g.visible.is_empty()))
        .child(toggle);
    let mut c = col()
        .w_full()
        .gap(2.0)
        .radius(6.0)
        .fill(p.bg_deep)
        .transition(rune::Transition::none())
        .motion(Spring::NONE);
    if g.kind != Kind::Ungrouped {
        c = c.child(head);
    }
    if !g.visible.is_empty() {
        let mut rows = col().key("rows").w_full().gap(2.0);
        for &idx in &g.visible {
            if let Some(tab) = s.tabs.get(idx) {
                rows = rows.child(preview_tab(s, p, tab, nav_order, show_hints, false));
            }
        }
        if g.kind != Kind::Ungrouped {
            let rail = el()
                .key("rail")
                .pin(Some(8.0), Some(3.0), None, Some(5.0))
                .w(1.5)
                .radius(1.0)
                .fill(look.rail)
                .a11y_hidden();
            c = c.child(col().key("items").w_full().pl(16.0).child(rail).child(rows));
        } else {
            c = c.child(rows);
        }
    }
    c
}
