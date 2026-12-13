//! Single grouped side-tab row (`tab_groups::list`), extracted from `tab_groups.rs` so both files
//! stay well under the file-size cap.

use rune_kit::shell::TabItemStatus;

use super::*;
use crate::tabs::groups::{self as tg, Group, Kind, drag};
use opencode_i18n::t;

/// Close-button slot (20 pt) plus 4 pt end offset (`tab_groups.rs` / `sections/row.rs`).
const END_CLEAR: f32 = 24.0;
const TITLE_FADE: f32 = 16.0;
/// Row horizontal chrome: 8 pt start pad + 16 pt avatar + 8 pt gap + 8 pt end pad.
const ROW_CHROME_W: f32 = 8.0 + 16.0 + 8.0 + 8.0;
/// Conservative safety buffer so shaped titles near the hover close boundary always keep the
/// dual-node crossfade.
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

pub(super) fn tab_row(
    s: &App,
    p: &Pal,
    g: &Group,
    t: &crate::tabs::Tab,
    tab_index: usize,
    nav_order: &[String],
    show_hints: bool,
) -> El {
    let uid = t.uid();
    let tkey = tg::tab_key(t);
    let draft = t.is_draft();
    let face = crate::view::tab_strip::face(s, t);
    let target = crate::view::tab_strip::target(s, t);
    let marked = s.kernel.slots.get(&crate::session_menu::MENUS).on.as_ref() == Some(&target);
    let active = !s.settings_open() && s.current_tab().as_deref() == Some(uid.as_str());
    let mark = crate::view::tab_strip::status(s, t);
    let muted = !draft && crate::session_menu::preferences::muted(&t.server, &t.id) && mark != Some(TabItemStatus::Busy);
    let shortcut = nav_order.iter().take(9).position(|u| u == &uid).map(|i| i + 1);
    let avatar = match (draft, shortcut) {
        (true, Some(n)) => crate::view::tab_strip::draft_avatar(p, active, n, show_hints),
        (true, None) => icon(&crate::view::tab_strip::DRAFT_PENCIL, 16.0).color(if active { p.icon } else { p.icon_muted }),
        (false, _) => crate::icons::tab_badge(s, p, face.project, &project_or_dir(face.project, face.dir), shortcut, show_hints),
    };
    let status_el = if muted {
        Some(super::super::pins::muted_mark(p))
    } else {
        match mark {
            Some(m @ (TabItemStatus::Busy | TabItemStatus::Attention)) => Some(super::super::sections::status_mark(p, m)),
            Some(m @ (TabItemStatus::Unread | TabItemStatus::Failed)) if !active => Some(super::super::sections::status_mark(p, m)),
            _ => None,
        }
    };
    let sel_key = format!("tab:{uid}");
    let multi_selected = super::super::selection::is_selected(s, &sel_key);
    let highlighted = active || multi_selected;
    let editing = crate::session_menu_view::field(s, p, &target, UI_MED);
    let is_editing = editing.is_some();
    let ink = if highlighted || (!muted && mark.is_some()) { p.text } else { p.muted };
    let make_title = || text(face.title.clone()).font(UI).color(ink).grow(1.0).shrink().a11y_hidden().dir(rune::Direction::Auto);
    let title_el = match editing {
        Some(field) => row().key("title").grow(1.0).shrink().min_w(0.0).child(field),
        None if status_el.is_some() || session_view::style::hover_none() => row()
            .key("title")
            .grow(1.0)
            .shrink()
            .min_w(0.0)
            .h(28.0)
            .center_y()
            .mr(END_CLEAR)
            .clip_fade_x_linear(0.0, TITLE_FADE)
            .child(make_title().truncate_fade_width(0.0).mr(-END_CLEAR)),
        None => {
            // When a non-active, status-free row's title conservatively cannot reach the hover
            // close slot, emit a single text node instead of duplicated pinned `rest` + `emph`
            // `group_opacity` crossfade layers.
            let indent = if g.kind != Kind::Ungrouped { 16.0 } else { 0.0 };
            let gutter = opencode_ui::scroller::gutter("tab-groups-scroll");
            let available_title_w = (*s.sidebar_w
                - super::super::INSET_START
                - super::super::INSET_END
                - gutter
                - indent
                - ROW_CHROME_W)
                .max(0.0);
            let clear_w = available_title_w - END_CLEAR - TITLE_FIT_SLACK;
            // Reserving `.pr(END_CLEAR)` alongside the same-direction check guarantees that neither
            // live narrow sidebar drags nor opposite-direction titles can ever collide with `×`.
            if !active
                && clear_w > 0.0
                && title_matches_ui_dir(&face.title)
                && rune::text::measure(&face.title, &[], UI, None).0 <= clear_w
            {
                row()
                    .key("title")
                    .grow(1.0)
                    .shrink()
                    .min_w(0.0)
                    .h(28.0)
                    .pr(END_CLEAR)
                    .center_y()
                    .child(make_title().truncate_fade_width(TITLE_FADE / UI.size))
            } else {
                let rest = row()
                    .key("rest")
                    .pin(Some(0.0), Some(0.0), Some(0.0), Some(0.0))
                    .center_y()
                    .child(make_title().truncate_fade_width(TITLE_FADE / UI.size))
                    .group_opacity(1.0, 0.0);
                let hov = row()
                    .key("emph")
                    .pin(Some(0.0), Some(0.0), Some(END_CLEAR), Some(0.0))
                    .center_y()
                    .clip_fade_x_linear(0.0, TITLE_FADE)
                    .child(make_title().truncate_fade_width(0.0).mr(-END_CLEAR))
                    .group_opacity(0.0, 1.0);
                el().key("title").grow(1.0).shrink().min_w(0.0).h(28.0).child(rest).child(hov)
            }
        }
    };
    let tail = (!is_editing).then(|| {
        let close_uid = uid.clone();
        let close_btn = row()
            .key(format!("tg-close-{uid}"))
            .role("button")
            .label_static(t!("common.closeTab"))
            .focusable(true)
            .absolute(0.0, 0.0)
            .size(20.0, 20.0)
            .center()
            .radius(4.0)
            .focus_inset(p)
            .hover(p.hover)
            .press(p.pressed)
            .on_press(move |s: &mut App, tx: &mut Tx| s.close_tab_animated(&close_uid, tx))
            .child(icon(&ic::XMARK_SMALL, 14.0).color(p.icon_muted));
        // Status mark and close button share the same out-of-flow 20×20 slot pinned 4 pt from
        // the row's end (matching `sections/row.rs`) so idle titles lose zero width.
        let mark_el = status_el.map(|m| {
            row()
                .key("mark")
                .absolute(0.0, 0.0)
                .size(20.0, 20.0)
                .center()
                .a11y_hidden()
                .group_opacity(1.0, 0.0)
                .child(m)
        });
        el().key("tail")
            .pin(None, Some(4.0), Some(4.0), None)
            .size(20.0, 20.0)
            .children(mark_el)
            .child(session_view::style::hover_reveal(close_btn))
    });

    let press_uid = uid.clone();
    let middle_uid = uid.clone();
    let dbl_target = target.clone();
    let hover_uid = uid.clone();
    let anchor_key = format!("tg-tab-{uid}");
    let hover_anchor = anchor_key.clone();
    let layout_key = format!("tab:{tkey}");
    let drag_tkey = tkey.clone();
    let drag_uid = uid.clone();
    let drag_gk = (g.kind != Kind::Ungrouped).then(|| g.key.clone());
    let drag_mid = g.manual_id().map(str::to_owned);

    let drag_st = &tg::state(s).drag;
    let combine = drag_st.combine_tab(&tkey);
    let dragging = drag_st.dragging_tab(&tkey);

    let (sel_press, sel_ctx) = (sel_key.clone(), sel_key);
    let mut slot = row()
        .key(anchor_key)
        .role("tab")
        .label(face.title.clone())
        .focus_selected(active)
        .w_full()
        .h(28.0)
        .px(8.0)
        .gap(8.0)
        .center_y()
        .radius(6.0)
        .focus_inset(p)
        .fill(if highlighted || dragging.is_some() { p.pressed } else if marked { p.hover } else { Color::TRANSPARENT })
        .hover(if highlighted || dragging.is_some() || marked { Color::TRANSPARENT } else { p.hover })
        .hover_group()
        .hover_motion(INSTANT, INSTANT)
        .motion(GLIDE)
        .transition(tab_transition(*s.appearance_state.reduced_motion))
        .matched(format!("{}-{uid}", crate::view::tab_strip::MATCHED))
        .on_layout_tx(move |s: &mut App, r: [f32; 4], tx: &mut Tx| record_rect(s, &layout_key, r, tx))
        .on_press(move |s: &mut App, tx: &mut Tx| {
            if super::super::selection::handle_press(s, &sel_press, tx) {
                return;
            }
            tg::tab_press(s, &press_uid, tx);
        })
        .closable_tab(move |s: &mut App, tx: &mut Tx| s.close_tab_animated(&middle_uid, tx))
        .on_double_press(move |s: &mut App, tx: &mut Tx| {
            tx.instant();
            s.begin_rename(&dbl_target);
        })
        .on_pointer_move_local(|s: &mut App, p: rune::PointerEvent, tx: &mut Tx| {
            s.preview_pointer_moved([p.window_x, p.window_y], tx);
        })
        .on_hover_change(move |s: &mut App, inside, tx: &mut Tx| {
            s.hover_prefetch(&hover_uid, inside, tx);
            s.preview_hover_at(&hover_uid, &hover_anchor, inside, tx);
        })
        .on_drag(move |s: &mut App, d: &mut Drag, tx: &mut Tx| {
            tab_drag(s, &drag_tkey, &drag_uid, tab_index, drag_gk.clone(), drag_mid.clone(), d, tx);
        })
        .child(el().size(16.0, 16.0).center().child(avatar))
        .child(title_el)
        .children(tail);

    if let Some((color, _)) = combine {
        let c = tint(color, p.dark);
        slot = slot.fill(c.bg).box_shadow(Pal::ring_in(c.rail));
    }
    if let Some((dy, lane)) = dragging {
        slot = if preview::has_overlay_box(s) {
            hide_for_overlay(slot)
        } else {
            let rtl = opencode_i18n::direction() == opencode_i18n::Direction::Rtl;
            let dx = match lane {
                Some(drag::LaneShift::In) => if rtl { -16.0 } else { 16.0 },
                Some(drag::LaneShift::Out) => if rtl { 16.0 } else { -16.0 },
                None => 0.0,
            };
            slot.raise().opacity(0.92).offset(dx, dy).offset_motion(rune::Anim::INSTANT)
        };
    } else {
        let shift = drag_st.tab_shift(&tkey);
        if shift != 0.0 {
            slot = slot.offset(0.0, shift);
        }
    }
    if muted {
        slot = slot.description(super::super::pins::muted_description(mark));
    }
    slot.on_secondary_press(move |s: &mut App, press: rune::PointerPress, tx: &mut Tx| {
        if super::super::selection::handle_context_menu(s, &sel_ctx, press, tx) {
            return;
        }
        crate::session_menu::open(s, target.clone(), press, tx);
    })
}