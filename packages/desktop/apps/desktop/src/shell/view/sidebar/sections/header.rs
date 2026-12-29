//! A section header, in the sidebar's one header look (`section_head`): its name, a count badge
//! after it while folded, and in the tabs' own end slot whether one of them works or waits. A
//! press folds it, a drag carries the section anywhere in the list, a double press or Rename
//! section names it in place, the end slot's ✕ removes it and a right-click opens its menu. A
//! project's group (Group by Project) has a + there instead, and its menu is the project's
//! (`project_head`). A tab dragged over it lights it: an accent wash and ring, its label bright.

use std::hash::{DefaultHasher, Hash, Hasher};
use std::rc::Rc;

use super::*;
use super::super::project_head;
use super::super::section_head;
use opencode_kit::servers::ServerKey;
use crate::tabs::sections::{self as sec, Drop, FIELD, LIVE, SECTIONS, Section, naming};
use opencode_i18n::t;
use opencode_ui::virtual_key::with_prefixed_key;
use rune::{Drag, Key};
use rune_kit::shell::TabItemStatus;

/// The header's height (`model::HEAD_H`), and the name field's inside it.
const H: f32 = super::HEAD_H;
const FIELD_H: f32 = 28.0;

/// What a folded section's tabs are doing, most pressing first.
fn mark(s: &App, tabs: &[usize]) -> Option<TabItemStatus> {
    let mut best = None;
    for status in tabs
        .iter()
        .filter_map(|&i| s.tabs.get(i))
        .filter_map(|t| crate::view::tab_strip::status(s, t))
    {
        match status {
            TabItemStatus::Busy => return Some(TabItemStatus::Busy),
            TabItemStatus::Attention => best = Some(TabItemStatus::Attention),
            _ => best = best.or(Some(TabItemStatus::Unread)),
        }
    }
    best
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
    let node = node
        .on_press(move |s: &mut App, tx: &mut Tx| sec::header_press(s, &toggle_id, tx))
        .on_drag(move |s: &mut App, d: &mut Drag, tx: &mut Tx| sec::header_drag(s, &drag_id, d, tx));
    // A project's group folds and moves among the groups; its name and menu come from the project.
    if sec::model::is_group(id) {
        return node.on_secondary_press(move |s: &mut App, press: rune::PointerPress, tx: &mut Tx| super::menu::project_group(s, &menu_id, press.into(), tx));
    }
    node.on_double_press(move |s: &mut App, tx: &mut Tx| sec::start_rename(s, &rename_id, tx))
        .on_secondary_press(move |s: &mut App, press: rune::PointerPress, tx: &mut Tx| super::menu::header(s, &menu_id, press.into(), tx))
}

/// The slot at a header's end, on the rows' status column: `status` while folded.
pub(crate) fn end_slot(p: &Pal, status: Option<TabItemStatus>, hover_hide: bool) -> El {
    let slot = el().key("end").size(super::row::SLOT, super::row::SLOT);
    match status.map(|m| super::row::in_slot(super::row::status_mark(p, m))) {
        Some(m) if hover_hide => slot.child(m.group_opacity(1.0, 0.0)),
        Some(m) => slot.child(m),
        None => slot,
    }
}

/// The remove ✕ of a section a person made.
fn remove_button(p: &Pal, id: &str) -> El {
    let id = id.to_owned();
    row()
        .key("remove")
        .role("button")
        .label_static(t!("rune.sections.remove"))
        .help(t!("rune.sections.remove"))
        .size(super::row::SLOT, super::row::SLOT)
        .center()
        .radius(4.0)
        .focus_inset(p)
        .hover(p.hover)
        .press(p.pressed)
        .on_press(move |s: &mut App, tx: &mut Tx| sec::remove_section(s, &id, tx))
        .child(icon(&ic::XMARK_SMALL, 14.0).color(p.icon_muted))
}

/// End slot for a removable section: swaps `status` for the remove ✕ on hover, or lays them
/// side-by-side when `hover_none()` keeps ✕ permanently visible.
fn removable_end_slot(p: &Pal, id: &str, status: Option<TabItemStatus>) -> El {
    action_end_slot(p, status, remove_button(p, id))
}

/// End slot for a project's group in either sort: `status`, swapped for the hidden toggle and
/// the + on hover (or laid side by side when `hover_none()` keeps actions visible).
pub(crate) fn project_end_slot(
    p: &Pal,
    status: Option<TabItemStatus>,
    server: ServerKey,
    project: model::Project,
    toggle: Option<(String, bool)>,
) -> El {
    let new = project_head::new_button(p, super::row::SLOT, server, project);
    let Some((toggle_id, showing_closed)) = toggle else {
        return action_end_slot(p, status, new);
    };
    let label = t!("rune.navigation.section.hidden");
    let toggle = row()
        .key("project-closed-toggle")
        .role("button")
        .label_static(label)
        .help(label)
        .size(super::row::SLOT, super::row::SLOT)
        .center()
        .radius(4.0)
        .focus_inset(p)
        .hover(p.hover)
        .press(p.pressed)
        .fill(if showing_closed { p.pressed } else { rune::Color::TRANSPARENT })
        .on_press(move |s: &mut App, _: &mut Tx| {
            let set = &mut crate::shell::navigation::state_mut(s).show_closed;
            if !set.remove(&toggle_id) {
                set.insert(toggle_id.clone());
            }
        })
        .child(
            icon(
                if showing_closed {
                    &crate::shell::navigation::row_actions::EYE
                } else {
                    &crate::shell::navigation::row_actions::EYE_OFF
                },
                14.0,
            )
            .color(if showing_closed { p.text } else { p.icon_muted }),
        );
    let slot = super::row::SLOT;
    let gap = super::row::SLOT_GAP;
    let actions_w = slot * 2.0 + gap;
    if session_view::style::hover_none() {
        let width = if status.is_some() { actions_w + slot + gap } else { actions_w };
        let mut slot_row = row().key("end").size(width, slot).gap(gap).center_y();
        if let Some(m) = status {
            slot_row = slot_row.child(
                row().key("mark").size(slot, slot).center().a11y_hidden().child(super::row::status_mark(p, m)),
            );
        }
        return slot_row.child(toggle).child(new);
    }
    let mut slot_el = el().key("end").size(actions_w, slot);
    if let Some(m) = status {
        slot_el = slot_el.child(
            row()
                .key("mark")
                .absolute(slot + gap, 0.0)
                .size(slot, slot)
                .center()
                .a11y_hidden()
                .group_opacity(1.0, 0.0)
                .child(super::row::status_mark(p, m)),
        );
    }
    slot_el.child(
        row()
            .key("actions")
            .absolute(0.0, 0.0)
            .size(actions_w, slot)
            .gap(gap)
            .center_y()
            .child(toggle.group_opacity(if showing_closed { 1.0 } else { 0.0 }, 1.0))
            .child(new.group_opacity(0.0, 1.0)),
    )
}

/// End slot that swaps `status` for `action` on hover, or lays them side-by-side when
/// `hover_none()` keeps `action` permanently visible.
fn action_end_slot(p: &Pal, status: Option<TabItemStatus>, action: El) -> El {
    let hover_none = session_view::style::hover_none();
    match (hover_none, status) {
        (true, Some(m)) => super::row::side_by_side_slot("end", super::row::status_mark(p, m), action),
        (_, status) => {
            let action = if hover_none { action } else { action.group_opacity(0.0, 1.0) };
            end_slot(p, status, true).child(action.absolute(0.0, 0.0))
        }
    }
}

/// Where a project group's new session starts: in `project`'s folder on its tabs' server.
pub(super) fn group_place(s: &App, tabs: &[usize], project: Option<&model::Project>) -> Option<(ServerKey, model::Project)> {
    let server = tabs.first().and_then(|&i| s.tabs.get(i))?.server.clone();
    Some((server, project?.clone()))
}

/// Visual-only header for the floating section drag preview in `preview.rs`, in the look the header
/// had under the pointer when picked up.
pub(super) fn preview_header(s: &App, p: &Pal, section: &Section, tabs: &[usize]) -> El {
    let collapsed = section.collapsed;
    let group = sec::model::is_group(&section.id);
    let label = section_head::label(section.name.clone(), p.muted, group);
    let status = collapsed.then(|| mark(s, tabs)).flatten();
    let project = group_project(s, section, tabs);
    let glyph = if group { group_place(s, tabs, project).map(|_| &ic::PLUS) } else { Some(&ic::XMARK_SMALL) };
    let glyph = glyph.map(|g| row().key("action").size(super::row::SLOT, super::row::SLOT).center().child(icon(g, 14.0).color(p.icon_muted)));
    let slot = match (glyph, status) {
        (Some(glyph), Some(m)) if session_view::style::hover_none() => super::row::side_by_side_slot("end", super::row::status_mark(p, m), glyph),
        (Some(glyph), _) => end_slot(p, None, false).child(glyph.absolute(0.0, 0.0)),
        (None, status) => end_slot(p, status, false),
    };
    row().key("head").w_full().h(H).pl(section_head::PAD_START).pr(4.0).gap(section_head::GAP).center_y().radius(section_head::RADIUS).fill(p.hover).motion(super::GLIDE)
        .children(group.then(|| group_avatar(s, p, section, project))).child(label).children(section_head::folded_count(s, p, collapsed, tabs.len())).child(el().grow(1.0))
        .child(section_head::tail(slot))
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

/// Borrowed project backing a Group by Project header, skipping the no-project folder group.
pub(super) fn group_project<'a>(s: &'a App, section: &Section, tabs: &[usize]) -> Option<&'a model::Project> {
    if section.id == sec::model::GROUP {
        return None;
    }
    tabs.first().and_then(|&i| s.tabs.get(i)).and_then(|t| crate::view::tab_strip::project_of(s, t))
}

/// A project's group's avatar (Group by Project): the project's badge, or a folder for no project.
fn group_avatar(s: &App, p: &Pal, section: &Section, project: Option<&model::Project>) -> El {
    let inner = if section.id == sec::model::GROUP {
        icon(&ic::FOLDER, 16.0).color(p.icon_muted)
    } else {
        crate::icons::badge(s, p, project, &section.name)
    };
    section_head::project_badge_slot(inner)
}

fn hash_env(p: &Pal, h: &mut DefaultHasher) {
    (
        (p.theme, p.generation, p.dark, p.forced, p.readable, opencode_ui::readability::stamp()),
        opencode_i18n::locale().id(),
        opencode_ui::scroller::device_scale().to_bits(),
        session_view::style::hover_none(),
        session_view::style::settled_software(),
    )
        .hash(h);
}

fn header_shell(
    p: &Pal,
    section: &Section,
    count: usize,
    hd: &HeaderDrag,
    suppress_hover: bool,
    head_key: &str,
) -> El {
    let focus_head = format!("head:{}", section.id);
    let head_anchor = head_key.to_owned();
    track_header_layout(
        section_head::motion(row().key(head_anchor.clone()).role("button").label(header_a11y(section, count)).expanded(!section.collapsed)
            .w_full().h(H).center_y().radius(section_head::RADIUS).focus_inset(p)
            .hover(if suppress_hover { Color::TRANSPARENT } else { p.hover }))
            .offset(0.0, hd.shift).opacity(if hd.dissolving { 0.28 } else { 1.0 })
            .on_focus_within_change(move |s: &mut App, focused, tx: &mut Tx| {
                sec::on_band_focus(s, &focus_head, &head_anchor, focused, tx);
            }),
        &section.id,
    )
}

pub(super) fn header(s: &App, p: &Pal, section: &Section, tabs: &[usize], hidden_sec: bool) -> El {
    let st = sec::state(s);
    let collapsed = section.collapsed;
    let count = tabs.len();
    let editing = st.naming.editing().filter(|(id, _)| *id == section.id).map(|(_, field)| field);
    let hd = HeaderDrag::of(st, section);
    if let Some(field) = editing {
        return with_prefixed_key("sec-head-", &section.id, |head_key| {
            header_shell(p, section, count, &hd, true, head_key)
                .child(name_field(p, field, section_head::PAD_START, section_head::RADIUS))
        });
    }
    let group = sec::model::is_group(&section.id);
    let has_badge = group && section.id != sec::model::GROUP;
    let project = has_badge.then(|| group_project(s, section, tabs)).flatten();
    let icons_ver = has_badge.then(|| {
        let _ = &*s.appearance_state.icons;
        (rune::Tracked::id(&s.appearance_state.icons), rune::Tracked::version(&s.appearance_state.icons))
    });
    let status = collapsed.then(|| mark(s, tabs)).flatten();
    let project_key = project.map(|pr| {
        (pr.id.as_str(), pr.name.as_str(), pr.directory.as_str(), pr.icon.source(&pr.id), pr.icon.color.as_str())
    });
    let shift_bits = if hd.shift == 0.0 { 0u32 } else { hd.shift.to_bits() };
    let mut h = DefaultHasher::new();
    0u8.hash(&mut h);
    hash_env(p, &mut h);
    (
        (icons_ver, project_key),
        (section.id.as_str(), section.name.as_str(), collapsed, collapsed.then_some(count)),
        (status, hidden_sec, s.settings.new_navigation.show_count),
        (hd.direct, hd.member, hd.dissolving, shift_bits),
    )
        .hash(&mut h);
    let ver = h.finish();
    let target = hd.direct || hd.member;
    with_prefixed_key("sec-head-", &section.id, |head_key| {
        rune::memo(head_key, ver, || {
            let head = header_shell(p, section, count, &hd, target || hidden_sec, head_key);
            let label = section_head::heading(section.name.clone(), if target { p.text } else { section_head::heading_ink(p) }, (!target).then_some(p.muted), group);
            let action = match group.then(|| group_place(s, tabs, project)).flatten() {
                Some((server, project)) => Some(project_head::new_button(p, super::row::SLOT, server, project)),
                None => (!group).then(|| remove_button(p, &section.id)),
            };
            let slot = match action {
                Some(action) => action_end_slot(p, status, action),
                None => end_slot(p, status, false),
            };
            let end = section_head::tail(slot);
            let avatar = group.then(|| group_avatar(s, p, section, project));
            let (wash, ring) = target_tint(p, hd.direct, hd.member).unwrap_or((Color::TRANSPARENT, 0.0));
            let head = head.pl(section_head::PAD_START).pr(section_head::PAD_END).gap(section_head::GAP)
                .children(avatar).child(label).children(section_head::folded_count(s, p, collapsed, count)).child(el().grow(1.0))
                .child(end);
            wire_header_actions(head.fill(wash).box_shadow(Pal::ring_in(p.accent.alpha(ring))), &section.id)
        })
    })
}

/// Section `id`'s header in the Recent sidebar (`key`): the same header over its sessions, folded
/// by the list's own collapse state. Folded, it counts them and shows the most pressing `status`
/// among them. A press folds it, a double press or Rename section names it in place, the end slot
/// removes it (its sessions go back to the list) and a right-click opens its menu.
#[allow(clippy::too_many_arguments)]
pub(crate) fn recent(s: &App, p: &Pal, key: &str, id: &str, name: &str, collapsed: bool, count: usize, status: Option<TabItemStatus>) -> El {
    let editing = sec::state(s).naming.editing().filter(|(cur, _)| *cur == id).map(|(_, field)| field);
    if let Some(field) = editing {
        let head = section_head::motion(row().key(key).role("button").label(if collapsed { format!("{name} ({count})") } else { name.to_owned() }).expanded(!collapsed)
            .w_full().h(H).center_y().radius(section_head::RADIUS).focus_inset(p));
        return head.child(name_field(p, field, section_head::PAD_START, section_head::RADIUS));
    }
    let shown_status = status.filter(|_| collapsed);
    let mut h = DefaultHasher::new();
    1u8.hash(&mut h);
    hash_env(p, &mut h);
    (key, id, name, collapsed, collapsed.then_some(count), shown_status, s.settings.new_navigation.show_count).hash(&mut h);
    let ver = h.finish();
    rune::memo(key, ver, || {
        let head = section_head::motion(row().key(key).role("button").label(if collapsed { format!("{name} ({count})") } else { name.to_owned() }).expanded(!collapsed)
            .w_full().h(H).center_y().radius(section_head::RADIUS).focus_inset(p));
        let slot = removable_end_slot(p, id, shown_status);
        let id: Rc<str> = Rc::from(id);
        let (toggle_id, rename_id, menu_id) = (Rc::clone(&id), Rc::clone(&id), id);
        head.hover(p.hover).pl(section_head::PAD_START).pr(section_head::PAD_END).gap(section_head::GAP)
            .child(section_head::heading(name.to_owned(), section_head::heading_ink(p), Some(p.muted), false))
            .children(section_head::folded_count(s, p, collapsed, count))
            .child(el().grow(1.0))
            .child(section_head::tail(slot))
            .on_press(move |s: &mut App, _: &mut Tx| sec::sessions::fold(s, &toggle_id))
            .on_double_press(move |s: &mut App, tx: &mut Tx| sec::start_rename(s, &rename_id, tx))
            .on_secondary_press(move |s: &mut App, press: rune::PointerPress, tx: &mut Tx| super::menu::recent_header(s, &menu_id, collapsed, press.into(), tx))
    })
}
/// The name field: a quiet well the width of a tab's pill under a hairline accent ring, the name
/// selected so typing replaces it, its text on the label's spine.
fn name_field(p: &Pal, field: &rune::TextEdit, pad_x: f32, radius: f32) -> El {
    // A 20 pt line box keeps the field's descenders inside its fade.
    let input = session_view::style::field(field, section_head::LABEL.lh(20.0))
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
