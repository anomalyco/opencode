//! A Whisper header: no box, no border, no colour; a faint label on the tabs' own spine (their
//! avatars' start edge), its disclosure triangle hung in the gutter before it (shown on hover, or
//! while folded), so the label never moves. Folded, it counts its tabs and shows whether one works
//! or waits, in the tabs' own end slot. A press folds it, a drag carries the section anywhere in
//! the list, a double press or Rename section names it in place, and a right-click opens its menu.
//! A tab dragged over it lights it: an accent wash and ring, its label bright.

use super::*;
use crate::tabs::sections::model::{PILL_HEAD_H, PILL_HEAD_RISE, SectionStyle, TRAY_INNER_RADIUS, TRAY_PAD_X};
use crate::tabs::sections::{self as sec, Drop, FIELD, LIVE, SECTIONS, Section, naming};
use opencode_i18n::t;
use rune::{Drag, Key};
use rune_kit::shell::TabItemStatus;

/// `text-[11.5px] font-medium`, a touch open: quieter than a tab's title.
const LABEL: TextStyle = TextStyle::new(11.5, 520.0).lh(16.0).tracking(0.12);
/// Crisp uppercase mono legend pill straddling `TrayPill`'s top edge.
const PILL_LABEL: TextStyle = TextStyle::new(9.5, 580.0).mono().lh(12.0).tracking(0.75);
/// A folded section's count, in even figures.
const COUNT: TextStyle = TextStyle::new(11.5, 500.0).lh(16.0).features("\"tnum\"");
/// The disclosure triangle's quarter turn.
const TURN: Spring = Spring::new(0.2, 0.0);
/// The triangle's 12 pt box, centred on the header's start edge: its ink hangs in the gutter,
/// 6 pt clear of the label.
const HANG: f32 = 6.0;
/// The header's height (`model::HEAD_H`), and the name field's inside it.
const H: f32 = super::HEAD_H;
const FIELD_H: f32 = 24.0;

/// What a folded section's tabs are doing, most pressing first.
fn mark(s: &App, tabs: &[usize]) -> Option<TabItemStatus> {
    let statuses: Vec<TabItemStatus> = tabs.iter().filter_map(|&i| s.tabs.get(i)).filter_map(|t| crate::view::tab_strip::status(s, t)).collect();
    [TabItemStatus::Busy, TabItemStatus::Attention].into_iter().find(|m| statuses.contains(m)).or_else(|| (!statuses.is_empty()).then_some(TabItemStatus::Unread))
}

fn header_inset(in_tray: bool) -> (f32, f32, f32) {
    if in_tray {
        (8.0 - TRAY_PAD_X, -(HANG + TRAY_PAD_X), TRAY_INNER_RADIUS)
    } else {
        (8.0, -HANG, 6.0)
    }
}

/// Visual-only Whisper header for the floating section drag preview in `preview.rs`.
pub(super) fn preview_header(s: &App, p: &Pal, section: &Section, tabs: &[usize], style: SectionStyle, lifted: bool) -> El {
    let collapsed = section.collapsed;
    let (pad_l, hang_x, radius) = header_inset(style.has_tray());
    let triangle = icon(&ic::FILL_TRIANGLE_DOWN, 12.0)
        .key("triangle")
        .color(p.icon_faint)
        .icon_rotation(if collapsed { -std::f32::consts::FRAC_PI_2 } else { 0.0 })
        .mirror_in_rtl();
    let disclosure = el()
        .key("disclosure")
        .pin(Some(hang_x), Some((H - 12.0) / 2.0), None, None)
        .size(12.0, 12.0)
        .center()
        .opacity(if collapsed && !lifted { 1.0 } else { 0.0 })
        .a11y_hidden()
        .child(triangle);
    let label = text(section.name.clone())
        .key("name")
        .font(LABEL)
        .color(if lifted { p.text } else { p.faint })
        .grow(1.0)
        .shrink()
        .min_w(0.0)
        .truncate()
        .dir(rune::Direction::Auto);
    let mut slot = el().key("end").size(super::row::SLOT, super::row::SLOT);
    let mut beside = None;
    if collapsed {
        let count = text(tabs.len().to_string()).key("count").font(COUNT).color(p.faint);
        match mark(s, tabs).map(|m| super::row::status_mark(p, m)) {
            Some(m) => {
                beside = Some(count);
                slot = slot.child(super::row::in_slot(m));
            }
            None => slot = slot.child(super::row::in_slot(count)),
        }
    }
    row()
        .key("head")
        .w_full()
        .h(H)
        .pl(pad_l)
        .pr(4.0)
        .gap(8.0)
        .center_y()
        .radius(radius)
        .motion(super::GLIDE)
        .child(disclosure)
        .child(label)
        .child(row().key("tail").gap(3.0).center_y().children(beside).child(slot))
}

/// Accent `(wash, ring_alpha)` when a dragged tab targets a section directly or via a member row.
fn target_tint(p: &Pal, direct: bool, member: bool) -> Option<(Color, f32)> {
    if direct {
        Some((p.accent.alpha(if p.dark { 0.16 } else { 0.12 }), 0.32))
    } else if member {
        Some((p.accent.alpha(if p.dark { 0.08 } else { 0.06 }), 0.18))
    } else {
        None
    }
}

fn pill_edge(p: &Pal) -> Color {
    if p.forced { p.text } else { p.text.alpha(if p.dark { 0.11 } else { 0.115 }) }
}

/// Layout-only pinned wrapper so Taffy clamps the shrink-wrapped pill directly to its section
/// block without reading `*s.sidebar_w` inside `"sidebar-list"`, and passes pointer hits through
/// outside the pill.
fn pill_wrap(key: impl Into<String>, pill: El) -> El {
    row()
        .key(key.into())
        .pin(Some(8.0), Some(-PILL_HEAD_RISE), Some(8.0), None)
        .h(PILL_HEAD_H)
        .paint_order(1)
        .child(pill)
}

fn pill_shell(p: &Pal, edge: Color) -> El {
    row()
        .h(PILL_HEAD_H)
        .shrink()
        .min_w(0.0)
        .px(5.5)
        .center_y()
        .radius(4.5)
        .fill(p.bg_deep)
        .box_shadow(Pal::ring_in(edge))
}

fn pill_label(title: String, color: Color) -> El {
    text(title)
        .key("name")
        .font(PILL_LABEL)
        .color(color)
        .shrink()
        .min_w(0.0)
        .truncate()
        .dir(rune::Direction::Auto)
}

/// Visual-only mono legend pill for floating `TrayPill` section drag previews in `preview.rs`.
pub(super) fn preview_pill_header(p: &Pal, section: &Section, tabs: &[usize], lifted: bool) -> El {
    let pill = pill_shell(p, pill_edge(p))
        .key("head-pill")
        .child(pill_label(pill_title(section, tabs.len()), if lifted { p.text } else { p.muted }));
    pill_wrap("head-pill-wrap", pill)
}

/// Crisp uppercase mono legend pill straddling the top edge of a borderless `TrayPill` section.
pub(super) fn pill_header(s: &App, p: &Pal, section: &Section, tabs: &[usize], hidden_sec: bool) -> El {
    let st = sec::state(s);
    let collapsed = section.collapsed;
    let direct_target = matches!(st.drag.drop(), Some(Drop::Into { id, .. }) if *id == section.id);
    let member_target = !direct_target && st.drag.joining_section(&section.members);
    let target = direct_target || member_target;
    let dissolving = st.drag.head_dissolving(&section.id);
    let head_shift = st.drag.head_shift(&section.id);
    let (toggle_id, rename_id, menu_id, drag_id, layout_key) = (
        section.id.clone(),
        section.id.clone(),
        section.id.clone(),
        section.id.clone(),
        format!("head:{}", section.id),
    );
    let tint = target_tint(p, direct_target, member_target);
    let edge = tint.map_or_else(|| pill_edge(p), |(_, a)| p.accent.alpha(a));
    let wash = tint.map(|(w, _)| w);
    let title = pill_title(section, tabs.len());
    let pill = pill_shell(p, edge)
        .key(format!("sec-head-{}", section.id))
        .role("button")
        .label(if collapsed { format!("{} ({})", section.name, tabs.len()) } else { section.name.clone() })
        .expanded(!collapsed)
        .hover(if target || hidden_sec { Color::TRANSPARENT } else { p.hover })
        .hover_group_focus()
        .hover_motion(INSTANT, INSTANT)
        .focus_inset(p)
        .motion(super::GLIDE)
        .offset(0.0, head_shift)
        .opacity(if dissolving { 0.28 } else { 1.0 })
        .children(wash.map(|c| el().key("wash").pin(Some(0.0), Some(0.0), Some(0.0), Some(0.0)).radius(4.5).fill(c).a11y_hidden()))
        .child(pill_label(title, if target { p.text } else { p.muted }).group_color(p.text))
        .on_layout_tx(move |s: &mut App, r: [f32; 4], tx: &mut Tx| {
            tx.live_only();
            s.kernel.slots.untracked(&LIVE).rects.borrow_mut().insert(layout_key.clone(), r);
        })
        .on_press(move |s: &mut App, tx: &mut Tx| sec::header_press(s, &toggle_id, tx))
        .on_drag(move |s: &mut App, d: &mut Drag, tx: &mut Tx| sec::header_drag(s, &drag_id, d, tx))
        .on_double_press(move |s: &mut App, tx: &mut Tx| sec::start_rename(s, &rename_id, tx))
        .on_secondary_press(move |s: &mut App, press: rune::PointerPress, tx: &mut Tx| super::menu::header(s, &menu_id, press.into(), tx));
    pill_wrap(format!("sec-head-wrap-{}", section.id), pill)
}

fn pill_title(section: &Section, count: usize) -> String {
    if section.collapsed {
        format!("{} · {count}", section.name.to_uppercase())
    } else {
        section.name.to_uppercase()
    }
}

pub(super) fn header(s: &App, p: &Pal, section: &Section, tabs: &[usize], style: SectionStyle, hidden_sec: bool) -> El {
    let st = sec::state(s);
    let collapsed = section.collapsed;
    let in_tray = style.has_tray();
    let (pad_l, hang_x, radius) = header_inset(in_tray);
    let editing = st.naming.editing().filter(|(id, _)| *id == section.id).map(|(_, field)| field);
    let direct_target = matches!(st.drag.drop(), Some(Drop::Into { id, .. }) if *id == section.id);
    let member_target = !direct_target && st.drag.joining_section(&section.members);
    let target = direct_target || member_target;
    let dissolving = st.drag.head_dissolving(&section.id);
    let head_shift = st.drag.head_shift(&section.id);

    let (toggle_id, rename_id, menu_id, drag_id, layout_key) = (
        section.id.clone(),
        section.id.clone(),
        section.id.clone(),
        section.id.clone(),
        format!("head:{}", section.id),
    );
    let a11y = if collapsed { format!("{} ({})", section.name, tabs.len()) } else { section.name.clone() };
    let mut head = row()
        .key(format!("sec-head-{}", section.id))
        .role("button")
        .label(a11y)
        .expanded(!collapsed)
        .w_full()
        .h(H)
        .center_y()
        .radius(radius)
        .focus_inset(p)
        .hover(if target || hidden_sec || editing.is_some() { Color::TRANSPARENT } else { p.hover })
        .hover_group_focus()
        .hover_motion(INSTANT, INSTANT)
        .motion(super::GLIDE)
        .offset(0.0, head_shift)
        .opacity(if dissolving { 0.28 } else { 1.0 })
        .on_layout_tx(move |s: &mut App, r: [f32; 4], tx: &mut Tx| {
            tx.live_only();
            s.kernel.slots.untracked(&LIVE).rects.borrow_mut().insert(layout_key.clone(), r);
        })
        .transition(rune::Transition::opacity().springs(rune::SpringPair::new(super::GLIDE, Spring::new(0.16, 0.0))));
    if let Some(field) = editing {
        return head.child(name_field(p, field, pad_l, radius));
    }
    let triangle = icon(&ic::FILL_TRIANGLE_DOWN, 12.0)
        .key("triangle")
        .color(p.icon_faint)
        .group_color(p.icon_muted)
        .icon_rotation(if collapsed { -std::f32::consts::FRAC_PI_2 } else { 0.0 })
        .motion(TURN)
        .mirror_in_rtl();
    let disclosure = el().key("disclosure").pin(Some(hang_x), Some((H - 12.0) / 2.0), None, None).size(12.0, 12.0).center().a11y_hidden().child(triangle);
    let disclosure = if hidden_sec {
        disclosure.opacity(0.0)
    } else if collapsed {
        disclosure
    } else {
        session_view::style::hover_reveal(disclosure).group_motion(INSTANT, INSTANT)
    };
    let label = text(section.name.clone())
        .key("name")
        .font(LABEL)
        .color(if target { p.text } else { p.faint })
        .group_color(p.text)
        .grow(1.0)
        .shrink()
        .min_w(0.0)
        .truncate()
        .dir(rune::Direction::Auto);
    let mut slot = el().key("end").size(super::row::SLOT, super::row::SLOT);
    let mut beside = None;
    if collapsed {
        let count = text(tabs.len().to_string()).key("count").font(COUNT).color(p.faint);
        match mark(s, tabs).map(|m| super::row::status_mark(p, m)) {
            Some(m) => {
                beside = Some(count);
                slot = slot.child(super::row::in_slot(m).group_opacity(1.0, 0.0));
            }
            None => slot = slot.child(super::row::in_slot(count).group_opacity(1.0, 0.0)),
        }
    }
    let id = section.id.clone();
    let remove = row()
        .key("remove")
        .role("button")
        .label_static(t!("rune.sections.remove"))
        .help(t!("rune.sections.remove"))
        .absolute(0.0, 0.0)
        .size(super::row::SLOT, super::row::SLOT)
        .center()
        .radius(4.0)
        .focus_inset(p)
        .hover(p.hover)
        .press(p.pressed)
        .on_press(move |s: &mut App, tx: &mut Tx| sec::remove_section(s, &id, tx))
        .child(icon(&ic::XMARK_SMALL, 14.0).color(p.icon_muted));
    let end = row().key("tail").gap(3.0).center_y().children(beside).child(slot.child(session_view::style::hover_reveal(remove)));
    let (wash, ring) = target_tint(p, direct_target, member_target).unwrap_or((Color::TRANSPARENT, 0.0));
    head = head
        .pl(pad_l)
        .pr(4.0)
        .gap(8.0)
        .child(disclosure)
        .child(label)
        .child(end)
        .fill(wash)
        .box_shadow(Pal::ring_in(p.accent.alpha(ring)))
        .on_press(move |s: &mut App, tx: &mut Tx| sec::header_press(s, &toggle_id, tx))
        .on_drag(move |s: &mut App, d: &mut Drag, tx: &mut Tx| sec::header_drag(s, &drag_id, d, tx))
        .on_double_press(move |s: &mut App, tx: &mut Tx| {
            sec::start_rename(s, &rename_id, tx);
        })
        .on_secondary_press(move |s: &mut App, press: rune::PointerPress, tx: &mut Tx| super::menu::header(s, &menu_id, press.into(), tx));
    head
}

/// The name field: a quiet well the width of a tab's pill under a hairline accent ring, the name
/// selected so typing replaces it, its text on the label's spine.
fn name_field(p: &Pal, field: &rune::TextEdit, pad_x: f32, radius: f32) -> El {
    let input = session_view::style::field(field, LABEL)
        .key(FIELD)
        .label(t!("rune.sections.name"))
        .placeholder(t!("rune.sections.name"), p.faint)
        .spellcheck(false)
        .single_line()
        .dir(rune::Direction::Auto)
        .truncate_fade()
        .w_full()
        .color(p.text)
        .caret(p.text, p.selection)
        .selection_style(p.field_selection)
        .on_edit_opt(|s: &mut App| s.kernel.slots.get_mut(&SECTIONS).naming.field_mut())
        .on_input_key(|s: &mut App, ev, tx| {
            if crate::undo::undo_chord(ev) == Some(false) {
                let untouched_create = sec::state(s)
                    .naming
                    .editing()
                    .is_some_and(|(id, f)| sec::state(s).naming.is_created(id) && f.history_len().0 == 0 && !f.is_composing());
                if untouched_create && sec::run_undo(s, false, tx) {
                    return true;
                }
                return false;
            }
            let event = match ev.key {
                Key::Enter => naming::Event::Commit,
                Key::Escape => naming::Event::Cancel,
                _ => return false,
            };
            sec::naming_step(s, event, tx);
            tx.blur();
            true
        });
    row()
        .key("name-field")
        .transition(rune::Transition::opacity().springs(rune::SpringPair::new(super::GLIDE, Spring::new(0.08, 0.0))))
        .grow(1.0)
        .shrink()
        .min_w(0.0)
        .h(FIELD_H)
        .px(pad_x)
        .center_y()
        .radius(radius)
        .fill(p.hover)
        .box_shadow(Pal::ring_in(p.accent.alpha(0.5)))
        .child(input)
}
