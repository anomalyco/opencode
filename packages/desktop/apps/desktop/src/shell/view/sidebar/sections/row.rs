//! A side tab in the sections list: pixel-identical to vertical `TabStrip` (`tab_strip/tab.rs`):
//! 28 pt tall, `px(8) gap(8)`, a 16 pt avatar, `text-[13px] font-medium` in `p.faint` (`p.muted`
//! when picked, `p.text` when open) running the full pill width at rest, and an out-of-flow 20 pt status/close
//! slot pinned 4 pt from the pill's end so inactive titles lose zero width.

use super::*;
use crate::tabs::sections::{self as sec, LIVE};
use opencode_i18n::t;
use rune::{Drag, PointerPress};
use rune_kit::shell::TabItemStatus;

/// The slot at a row's end, 4 pt in from it (matching `TabStrip`, `tab-nav.css:4`): a tab's
/// mark, a folded section's, and the button that takes the mark's place under the pointer, all
/// on one column down the list.
pub(super) const SLOT: f32 = 20.0;
pub(super) const SLOT_END: f32 = 4.0;
const END_CLEAR: f32 = SLOT + SLOT_END;
const TITLE_FADE: f32 = 16.0;
/// Row horizontal chrome: 8 pt start pad + 16 pt avatar + 8 pt gap + 8 pt end pad.
const ROW_CHROME_W: f32 = 8.0 + 16.0 + 8.0 + 8.0;
/// Conservative slack so shaped titles near the hover close boundary always keep the dual-node pair.
const TITLE_FIT_SLACK: f32 = 2.0;

/// Returns `true` when `title` is guaranteed to align to the UI's inline-start edge under
/// `Direction::Auto` (same-direction text with no strong opposite-direction characters).
fn title_matches_ui_dir(title: &str) -> bool {
    if opencode_i18n::direction() == opencode_i18n::Direction::Rtl {
        return false;
    }
    !title.chars().any(|c| {
        matches!(
            c,
            '\u{0590}'..='\u{08FF}'
                | '\u{200F}'
                | '\u{202B}'
                | '\u{202E}'
                | '\u{2067}'
                | '\u{FB1D}'..='\u{FDFF}'
                | '\u{FE70}'..='\u{FEFF}'
        )
    })
}
const BADGE_FONT: TextStyle = TextStyle::new(11.0, 560.0).lh(14.0).features("\"tnum\"");

/// `what` centred in the slot, out of flow: the button that shares the slot can't push it aside.
pub(super) fn in_slot(what: El) -> El {
    row().key("mark").absolute(0.0, 0.0).size(SLOT, SLOT).center().a11y_hidden().child(what)
}

/// What a status draws in a row's slot: the busy glyph, or a status dot.
pub(crate) fn status_mark(p: &Pal, status: TabItemStatus) -> El {
    use session_view::style::{DOT, Dot, status_dot};
    match status {
        TabItemStatus::Busy => session_view::style::tab_busy_glyph(&crate::palette::kit(p), 14.0),
        TabItemStatus::Attention => status_dot(p, Dot::Attention, DOT),
        TabItemStatus::Unread => status_dot(p, Dot::Unread, DOT),
        TabItemStatus::Failed => status_dot(p, Dot::Failed, DOT),
        TabItemStatus::Saved => icon(&ic::CHECK, 14.0).color(p.success),
    }
}

struct PillBuilt {
    pill: El,
    title_text: String,
    active: bool,
    marked: bool,
    is_editing: bool,
    muted: bool,
    raw_mark: Option<TabItemStatus>,
    selection_ring: Color,
}

#[allow(clippy::too_many_arguments)]
fn build_pill(
    s: &App,
    p: &Pal,
    t: &crate::tabs::Tab,
    nav_order: &[String],
    show_hints: bool,
    lifted: bool,
    drag_count: Option<usize>,
    preview_only: bool,
) -> PillBuilt {
    let st = sec::state(s);
    let uid = t.uid();
    let draft = t.is_draft();
    let face = crate::view::tab_strip::face(s, t);
    let target = crate::view::tab_strip::target(s, t);
    let marked = !preview_only && s.kernel.slots.get(&crate::session_menu::MENUS).on.as_ref() == Some(&target);
    let active = !s.settings_open() && s.current_tab().as_deref() == Some(uid.as_str());
    let picked = st.selection.contains(&uid);
    let raw_mark = crate::view::tab_strip::status(s, t);
    let muted = !draft && crate::session_menu::preferences::muted(&t.server, &t.id) && raw_mark != Some(TabItemStatus::Busy);
    let mark = if muted { None } else { raw_mark };
    let shortcut = nav_order.iter().take(9).position(|u| u == &uid).map(|i| i + 1);
    let avatar = match (draft, shortcut) {
        (true, Some(n)) => crate::view::tab_strip::draft_avatar(p, active, n, show_hints),
        (true, None) => icon(&crate::view::tab_strip::DRAFT_PENCIL, 16.0).color(if active { p.icon } else { p.icon_muted }),
        (false, _) => crate::icons::tab_badge(s, p, face.project, &project_or_dir(face.project, face.dir), shortcut, show_hints),
    };
    let status = mark.filter(|m| !active || matches!(m, TabItemStatus::Busy | TabItemStatus::Attention)).map(|m| status_mark(p, m));
    let editing = if preview_only { None } else { crate::session_menu_view::field(s, p, &target, UI_MED) };
    let is_editing = editing.is_some();
    let font = TextStyle { weight: UI_MED.weight, tracking: 0.0, ..UI };
    let ink = if active { p.text } else if picked { p.muted } else { p.faint };
    let make_label = || text(face.title.clone()).font(font).color(ink).grow(1.0).shrink().a11y_hidden().dir(rune::Direction::Auto);
    let title = match editing {
        Some(field) => row().key("title").grow(1.0).shrink().min_w(0.0).child(field),
        None if active || status.is_some() || drag_count.is_some() || session_view::style::hover_none() => {
            row().key("title").grow(1.0).shrink().min_w(0.0).h_full().center_y().mr(END_CLEAR)
                .clip_fade_x_linear(0.0, TITLE_FADE).child(make_label().truncate_fade_width(0.0).mr(-END_CLEAR))
        }
        None if preview_only => {
            row().key("title").grow(1.0).shrink().min_w(0.0).h_full().center_y().child(make_label().truncate_fade_width(TITLE_FADE / font.size))
        }
        None => {
            // Non-active, status-free, same-direction rows whose title conservatively cannot reach
            // the hover close slot emit a single text node instead of duplicated `rest` + `emph`
            // `group_opacity` crossfade layers. Reserving `.pr(END_CLEAR)` on the wrapper ensures
            // even a live narrow sidebar drag can never push text into the `×` button.
            let available_title_w = (*s.sidebar_w - super::super::INSET_START - super::super::INSET_END - ROW_CHROME_W).max(0.0);
            let clear_w = available_title_w - END_CLEAR - TITLE_FIT_SLACK;
            if clear_w > 0.0
                && title_matches_ui_dir(&face.title)
                && rune::text::measure(&face.title, &[], font, None).0 <= clear_w
            {
                row().key("title").grow(1.0).shrink().min_w(0.0).h_full().pr(END_CLEAR).center_y()
                    .child(make_label().truncate_fade_width(TITLE_FADE / font.size))
            } else {
                let rest = row().key("rest").pin(Some(0.0), Some(0.0), Some(0.0), Some(0.0)).center_y()
                    .child(make_label().truncate_fade_width(TITLE_FADE / font.size)).group_opacity(1.0, 0.0);
                let hov = row().key("emph").pin(Some(0.0), Some(0.0), Some(END_CLEAR), Some(0.0)).center_y()
                    .clip_fade_x_linear(0.0, TITLE_FADE).child(make_label().truncate_fade_width(0.0).mr(-END_CLEAR)).group_opacity(0.0, 1.0);
                el().key("title").grow(1.0).shrink().min_w(0.0).h_full().child(rest).child(hov)
            }
        }
    };
    let cut = |e: El| e.transition(rune::Transition::none()).motion_intent(rune::MotionIntent::CUT);
    let tail_box = || el().key("tail").pin(None, Some((super::ROW_H - SLOT) * 0.5), Some(SLOT_END), None).size(SLOT, SLOT);
    let tail = (!is_editing).then(|| match drag_count {
        Some(n) => Some(cut(row().key("drag-count").pin(None, Some(5.0), Some(SLOT_END), None).h(18.0).min_w(18.0).px(5.0)
            .center().radius(9.0).fill(p.bg_accent).a11y_hidden().child(text(n.to_string()).font(BADGE_FONT).color(Color::WHITE)))),
        None if preview_only => status.map(|m| cut(tail_box().child(in_slot(m)))),
        None => {
            let close_uid = uid.clone();
            let close = row().key(format!("sec-close-{uid}")).role("button").label_static(t!("common.closeTab")).focusable(true)
                .absolute(0.0, 0.0).size(SLOT, SLOT).center().radius(4.0).focus_inset(p).hover(p.hover).press(p.pressed)
                .on_press(move |s: &mut App, tx: &mut Tx| s.close_tab_animated(&close_uid, tx))
                .child(icon(&ic::XMARK_SMALL, 14.0).color(p.icon_muted));
            Some(cut(tail_box().children(status.map(|m| in_slot(m).group_opacity(1.0, 0.0))).child(session_view::style::hover_reveal(close).instant_changes())))
        }
    }).flatten();
    let fill = if active || lifted {
        p.pressed
    } else if marked {
        p.hover
    } else if picked {
        super::look::pick_fill(p)
    } else {
        Color::TRANSPARENT
    };
    let selection_ring = if p.forced { p.text } else { p.q.border_strong };
    let mut pill = row()
        .w_full()
        .h(super::ROW_H)
        .px(8.0)
        .gap(8.0)
        .center_y()
        .radius(6.0)
        .fill(p.bg_deep)
        .child(super::look::wash(fill))
        .child(el().size(16.0, 16.0).center().a11y_hidden().child(avatar))
        .child(title)
        .children((!draft && !preview_only).then(|| super::super::pins::speaker_mark(s, p, &t.id)).flatten().map(|m| m.mr(END_CLEAR - 8.0)))
        .children(tail);
    pill = if lifted {
        pill.motion(super::GLIDE).elevate(p.floating)
    } else {
        let motion = if preview_only { super::GLIDE } else { Spring::NONE };
        pill.motion(motion).box_shadow(Pal::ring_in(super::look::pill_ring(p, picked)))
    };
    PillBuilt {
        pill,
        title_text: face.title,
        active,
        marked,
        is_editing,
        muted,
        raw_mark,
        selection_ring,
    }
}

/// Visual-only tab pill for the floating shell drag overlay (single tab, multi-tab stack, or
/// member row inside a dragged section block).
#[allow(clippy::too_many_arguments)]
pub(super) fn preview_tab(
    s: &App,
    p: &Pal,
    t: &crate::tabs::Tab,
    nav_order: &[String],
    show_hints: bool,
    lifted: bool,
    drag_count: Option<usize>,
) -> El {
    let built = build_pill(s, p, t, nav_order, show_hints, lifted, drag_count, true);
    let stacked = drag_count.map(|_| {
        el().key("stack")
            .pin(Some(3.0), Some(3.0), Some(3.0), None)
            .h(super::ROW_H)
            .radius(6.0)
            .fill(p.bg_deep)
            .box_shadow(Pal::ring_in(built.selection_ring))
            .a11y_hidden()
    });
    let mut wrap = el().w_full().h(super::ROW_H).children(stacked).child(built.pill.key("pill"));
    if built.muted {
        wrap = super::super::pins::marked_slot(wrap, super::super::pins::muted_mark(p), built.raw_mark);
    }
    wrap
}

/// `place`: whether it flies above the others (its section was just made) or hides behind the
/// overlay drag/settle preview.
pub(super) fn tab_row(s: &App, p: &Pal, t: &crate::tabs::Tab, index: usize, nav_order: &[String], show_hints: bool, place: super::look::Place) -> El {
    let st = sec::state(s);
    let uid = t.uid();
    let hidden_by_preview = place.hidden;
    let built = build_pill(s, p, t, nav_order, show_hints, false, None, false);
    let (press_uid, middle_uid, hover_uid, drag_uid, menu_uid) = (uid.clone(), uid.clone(), uid.clone(), uid.clone(), uid.clone());
    let anchor = format!("sec-tab-{uid}");
    let hover_anchor = anchor.clone();
    let layout_key = format!("row:{uid}");
    let target = crate::view::tab_strip::target(s, t);
    let mut r = built
        .pill
        .key(anchor)
        .role("tab")
        .label(built.title_text)
        .focus_selected(built.active)
        .focus_inset(p)
        .hover(if built.active || hidden_by_preview || built.marked || built.is_editing { Color::TRANSPARENT } else { p.hover })
        .hover_group_focus()
        .hover_motion(INSTANT, INSTANT)
        .on_layout_tx(move |s: &mut App, r: [f32; 4], tx: &mut Tx| {
            tx.live_only();
            s.kernel.slots.untracked(&LIVE).rects.borrow_mut().insert(layout_key.clone(), r);
        });
    if !built.is_editing {
        r = r
            .on_press(move |s: &mut App, tx: &mut Tx| sec::press(s, &press_uid, tx))
            .closable_tab(move |s: &mut App, tx: &mut Tx| s.close_tab_animated(&middle_uid, tx))
            .on_double_press(move |s: &mut App, tx: &mut Tx| {
                tx.instant();
                s.begin_rename(&target);
            })
            .on_pointer_move_local(|s: &mut App, p: rune::PointerEvent, tx: &mut Tx| {
                s.preview_pointer_moved([p.window_x, p.window_y], tx);
            })
            .on_hover_change(move |s: &mut App, inside, tx: &mut Tx| {
                s.hover_prefetch(&hover_uid, inside, tx);
                s.preview_hover_at(&hover_uid, &hover_anchor, inside, tx);
            })
            .on_drag(move |s: &mut App, d: &mut Drag, tx: &mut Tx| sec::tab_drag(s, &drag_uid, index, d, tx))
            .on_secondary_press(move |s: &mut App, press: PointerPress, tx: &mut Tx| super::menu::tab(s, &menu_uid, press, tx));
    }
    let mut slot = el()
        .key(format!("sec-slot-{uid}"))
        .w_full()
        .h(super::SLOT_H)
        .py(super::REACH)
        .motion(super::GLIDE)
        .transition(super::tab_transition(*s.appearance_state.reduced_motion))
        .matched(format!("{}-{uid}", crate::view::tab_strip::MATCHED))
        .child(r);
    if built.muted {
        slot = super::super::pins::marked_slot(slot, super::super::pins::muted_mark(p), built.raw_mark);
    }
    slot = if place.over { slot.raise() } else { slot };
    if hidden_by_preview {
        slot.opacity(0.0).opacity_motion(rune::Spring::NONE).offset(0.0, 0.0).offset_motion(rune::Anim::INSTANT).motion_intent(rune::MotionIntent::CUT)
    } else {
        slot.opacity(1.0).opacity_motion(rune::Spring::NONE).offset(0.0, st.drag.tab_shift(&uid)).motion_intent(rune::MotionIntent::CUT)
    }
}