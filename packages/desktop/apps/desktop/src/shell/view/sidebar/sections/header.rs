//! A Whisper header: no box, no border, no colour; a faint label on the tabs' own spine (their
//! avatars' start edge), its disclosure triangle hung in the gutter before it (shown on hover, or
//! while folded), so the label never moves. Folded, it counts its tabs and shows whether one works
//! or waits, in the tabs' own end slot. A press folds it, a drag carries the section anywhere in
//! the list, a double press or Rename section names it in place, and a right-click opens its menu.
//! A tab dragged over it lights it: an accent wash and ring, its label bright.

use super::*;
use crate::tabs::sections::{self as sec, Drop, FIELD, LIVE, SECTIONS, Section, naming};
use opencode_i18n::t;
use rune::{Drag, Key};
use rune_kit::shell::TabItemStatus;

/// `text-[11.5px] font-medium`, a touch open: quieter than a tab's title.
pub(super) const LABEL: TextStyle = TextStyle::new(11.5, 520.0).lh(16.0).tracking(0.12);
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



struct HeaderDrag {
    direct: bool,
    member: bool,
    dissolving: bool,
    shift: f32,
}

impl HeaderDrag {
    fn of(st: &sec::SectionsState, section: &Section) -> Self {
        let direct = matches!(st.drag.drop(), Some(Drop::Into { id, .. }) if *id == section.id);
        let member = !direct && st.drag.joining_section(&section.members);
        Self { direct, member, dissolving: st.drag.head_dissolving(&section.id), shift: st.drag.head_shift(&section.id) }
    }
}

fn header_a11y(section: &Section, count: usize) -> String {
    if section.collapsed { format!("{} ({count})", section.name) } else { section.name.clone() }
}

fn track_header_layout(node: El, id: &str) -> El {
    let layout_key = format!("head:{id}");
    node.on_layout_tx(move |s: &mut App, r: [f32; 4], tx: &mut Tx| {
        tx.live_only();
        s.kernel.slots.untracked(&LIVE).rects.borrow_mut().insert(layout_key.clone(), r);
    })
}

fn wire_header_actions(node: El, id: &str) -> El {
    let (toggle_id, drag_id, rename_id, menu_id) = (id.to_owned(), id.to_owned(), id.to_owned(), id.to_owned());
    let node = node.on_press(move |s: &mut App, tx: &mut Tx| sec::header_press(s, &toggle_id, tx));
    // A project's group only folds: its name and place come from the project.
    if sec::model::is_group(id) {
        return node;
    }
    node.on_drag(move |s: &mut App, d: &mut Drag, tx: &mut Tx| sec::header_drag(s, &drag_id, d, tx))
        .on_double_press(move |s: &mut App, tx: &mut Tx| sec::start_rename(s, &rename_id, tx))
        .on_secondary_press(move |s: &mut App, press: rune::PointerPress, tx: &mut Tx| super::menu::header(s, &menu_id, press.into(), tx))
}

fn disclosure_box(p: &Pal, hang_x: f32, collapsed: bool, interactive: bool) -> El {
    let mut tri = icon(&ic::FILL_TRIANGLE_DOWN, 12.0).key("triangle").color(p.icon_faint)
        .icon_rotation(if collapsed { -std::f32::consts::FRAC_PI_2 } else { 0.0 }).mirror_in_rtl();
    if interactive { tri = tri.group_color(p.icon_muted).motion(TURN); }
    el().key("disclosure").pin(Some(hang_x), Some((H - 12.0) / 2.0), None, None).size(12.0, 12.0).center().a11y_hidden().child(tri)
}

fn collapsed_tail(s: &App, p: &Pal, tabs: &[usize], collapsed: bool, hover_hide: bool) -> (Option<El>, Option<El>, El, bool) {
    let mut slot = el().key("end").size(super::row::SLOT, super::row::SLOT);
    let mut beside = None;
    let hidden_draft = collapsed && super::super::pins::any_hidden_tab_draft(s, tabs);
    let draft_el = hidden_draft.then(|| super::super::pins::draft_mark(p));
    if collapsed {
        let count = text(tabs.len().to_string()).key("count").font(COUNT).color(p.faint);
        let wrap = |inner: El| if hover_hide { super::row::in_slot(inner).group_opacity(1.0, 0.0) } else { super::row::in_slot(inner) };
        match mark(s, tabs).map(|m| super::row::status_mark(p, m)) {
            Some(m) => { beside = Some(count); slot = slot.child(wrap(m)); }
            None => slot = slot.child(wrap(count)),
        }
    }
    (draft_el, beside, slot, hidden_draft)
}

/// Visual-only Whisper header for the floating section drag preview in `preview.rs`.
pub(super) fn preview_header(s: &App, p: &Pal, section: &Section, tabs: &[usize], lifted: bool) -> El {
    let collapsed = section.collapsed;
    let disclosure = disclosure_box(p, -HANG, collapsed, false).opacity(if collapsed && !lifted { 1.0 } else { 0.0 });
    let label = text(section.name.clone()).key("name").font(LABEL).color(if lifted { p.text } else { p.faint })
        .grow(1.0).shrink().min_w(0.0).truncate().dir(rune::Direction::Auto);
    let (draft_el, beside, slot, _) = collapsed_tail(s, p, tabs, collapsed, false);
    row().key("head").w_full().h(H).pl(8.0).pr(4.0).gap(8.0).center_y().radius(6.0).motion(super::GLIDE)
        .child(disclosure).child(label).child(row().key("tail").gap(3.0).center_y().children(draft_el).children(beside).child(slot))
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

/// A project's group's avatar (Group by Project): the project's badge, or a folder for no project.
fn group_avatar(s: &App, p: &Pal, section: &Section, tabs: &[usize]) -> El {
    let project = tabs.first().and_then(|&i| s.tabs.get(i)).and_then(|t| crate::view::tab_strip::face(s, t).project);
    let inner = if section.id == sec::model::GROUP {
        icon(&ic::FOLDER, 14.0).color(p.icon_muted)
    } else {
        crate::icons::badge(s, p, project, &section.name)
    };
    el().key("avatar").size(16.0, 16.0).center().child(inner)
}

/// `options` puts the List options button before the end slot (the list's first header).
pub(super) fn header(s: &App, p: &Pal, section: &Section, tabs: &[usize], hidden_sec: bool, options: bool) -> El {
    let group = sec::model::is_group(&section.id);
    let st = sec::state(s);
    let collapsed = section.collapsed;
    let (pad_l, hang_x, radius) = (8.0, -HANG, 6.0);
    let editing = st.naming.editing().filter(|(id, _)| *id == section.id).map(|(_, field)| field);
    let hd = HeaderDrag::of(st, section);
    let target = hd.direct || hd.member;
    let focus_head = format!("head:{}", section.id);
    let head_anchor = format!("sec-head-{}", section.id);
    let head = track_header_layout(
        row().key(head_anchor.clone()).role("button").label(header_a11y(section, tabs.len())).expanded(!collapsed)
            .w_full().h(H).center_y().radius(radius).focus_inset(p)
            .hover(if target || hidden_sec || editing.is_some() { Color::TRANSPARENT } else { p.hover })
            .hover_group_focus().hover_motion(INSTANT, INSTANT)
            .motion(super::GLIDE).offset(0.0, hd.shift).opacity(if hd.dissolving { 0.28 } else { 1.0 })
            .transition(rune::Transition::opacity().springs(rune::SpringPair::new(super::GLIDE, Spring::new(0.16, 0.0))))
            .on_focus_within_change(move |s: &mut App, focused, tx: &mut Tx| {
                sec::on_band_focus(s, &focus_head, &head_anchor, focused, tx);
            }),
        &section.id,
    );
    if let Some(field) = editing {
        return head.child(name_field(p, field, pad_l, radius));
    }
    let disclosure = disclosure_box(p, hang_x, collapsed, true);
    let disclosure = if hidden_sec {
        disclosure.opacity(0.0)
    } else if collapsed {
        disclosure
    } else {
        session_view::style::hover_reveal(disclosure).group_motion(INSTANT, INSTANT)
    };
    let label = text(section.name.clone()).key("name").font(LABEL).color(if target { p.text } else { p.faint })
        .group_color(p.text).grow(1.0).shrink().min_w(0.0).truncate().dir(rune::Direction::Auto);
    let (draft_el, beside, slot, hidden_draft) = collapsed_tail(s, p, tabs, collapsed, true);
    let id = section.id.clone();
    let remove = row().key("remove").role("button").label_static(t!("rune.sections.remove")).help(t!("rune.sections.remove"))
        .absolute(0.0, 0.0).size(super::row::SLOT, super::row::SLOT).center().radius(4.0)
        .focus_inset(p).hover(p.hover).press(p.pressed)
        .on_press(move |s: &mut App, tx: &mut Tx| sec::remove_section(s, &id, tx))
        .child(icon(&ic::XMARK_SMALL, 14.0).color(p.icon_muted));
    let slot = if group { slot } else { slot.child(session_view::style::hover_reveal(remove)) };
    let end = row().key("tail").gap(3.0).center_y().children(draft_el).children(beside).child(slot);
    let avatar = group.then(|| group_avatar(s, p, section, tabs));
    let options = options.then(|| crate::shell::navigation::customize::button(s, p));
    let (wash, ring) = target_tint(p, hd.direct, hd.member).unwrap_or((Color::TRANSPARENT, 0.0));
    let head = if hidden_draft { head.description_static(t!("rune.sidebar.unsentDraft")) } else { head };
    wire_header_actions(
        head.pl(pad_l).pr(4.0).gap(8.0).child(disclosure).children(avatar).child(label).children(options).child(end).fill(wash).box_shadow(Pal::ring_in(p.accent.alpha(ring))),
        &section.id,
    )
}

/// Section `id`'s header in the Recent sidebar (`key`): the same Whisper header over its sessions,
/// folded by the list's own collapse state. Folded, it counts them and shows the most pressing
/// `status` among them. A press folds it, a double press or Rename section names it in place, the
/// end slot removes it (its sessions go back to the list) and a right-click opens its menu.
#[allow(clippy::too_many_arguments)]
pub(crate) fn recent(s: &App, p: &Pal, key: String, id: &str, name: &str, collapsed: bool, count: usize, status: Option<TabItemStatus>) -> El {
    let head = row().key(key).role("button").label(if collapsed { format!("{name} ({count})") } else { name.to_owned() }).expanded(!collapsed)
        .w_full().h(H).center_y().radius(6.0).focus_inset(p).hover_group_focus().hover_motion(INSTANT, INSTANT);
    if let Some((_, field)) = sec::state(s).naming.editing().filter(|(editing, _)| *editing == id) {
        return head.child(name_field(p, field, 8.0, 6.0));
    }
    let disclosure = disclosure_box(p, -HANG, collapsed, true);
    let disclosure = if collapsed { disclosure } else { session_view::style::hover_reveal(disclosure).group_motion(INSTANT, INSTANT) };
    let label = text(name.to_owned()).key("name").font(LABEL).color(p.faint)
        .group_color(p.text).grow(1.0).shrink().min_w(0.0).truncate().dir(rune::Direction::Auto);
    let mut slot = el().key("end").size(super::row::SLOT, super::row::SLOT);
    let mut beside = None;
    if collapsed {
        let count = text(count.to_string()).key("count").font(COUNT).color(p.faint);
        let wrap = |inner: El| super::row::in_slot(inner).group_opacity(1.0, 0.0);
        match status.map(|m| super::row::status_mark(p, m)) {
            Some(m) => { beside = Some(count); slot = slot.child(wrap(m)); }
            None => slot = slot.child(wrap(count)),
        }
    }
    let (remove_id, toggle_id, rename_id, menu_id) = (id.to_owned(), id.to_owned(), id.to_owned(), id.to_owned());
    let remove = row().key("remove").role("button").label_static(t!("rune.sections.remove")).help(t!("rune.sections.remove"))
        .absolute(0.0, 0.0).size(super::row::SLOT, super::row::SLOT).center().radius(4.0)
        .focus_inset(p).hover(p.hover).press(p.pressed)
        .on_press(move |s: &mut App, tx: &mut Tx| sec::remove_section(s, &remove_id, tx))
        .child(icon(&ic::XMARK_SMALL, 14.0).color(p.icon_muted));
    let end = row().key("tail").gap(3.0).center_y().children(beside).child(slot.child(session_view::style::hover_reveal(remove)));
    head.hover(p.hover).pl(8.0).pr(4.0).gap(8.0).child(disclosure).child(label).child(end)
        .on_press(move |s: &mut App, _: &mut Tx| sec::sessions::fold(s, &toggle_id))
        .on_double_press(move |s: &mut App, tx: &mut Tx| sec::start_rename(s, &rename_id, tx))
        .on_secondary_press(move |s: &mut App, press: rune::PointerPress, tx: &mut Tx| super::menu::recent_header(s, &menu_id, collapsed, press.into(), tx))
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
