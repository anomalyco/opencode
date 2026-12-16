//! Single grouped side-tab row (`tab_groups::list`), extracted from `tab_groups.rs` so both files
//! stay well under the file-size cap.

use std::hash::{DefaultHasher, Hash, Hasher};

use rune_kit::shell::TabItemStatus;

use super::*;
use crate::session_menu::Target;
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

/// Shared list-level visual/tracked inputs hoisted once in `tab_groups::list` so per-row
/// `rune::memo` hits keep enclosing subscriptions intact without redundant reads.
#[derive(Clone, Copy)]
pub(super) struct RowCtx<'a> {
    pal_key: (usize, u64, bool, bool, bool, u16),
    icons_ver: (u64, u64),
    scale_bits: u32,
    font_epoch: u64,
    locale_id: &'static str,
    hover_none: bool,
    reduced_motion: bool,
    show_hints: bool,
    sidebar_w: f32,
    gutter: f32,
    pub(super) current_tab: Option<&'a str>,
    menu_on: Option<&'a Target>,
}

impl<'a> RowCtx<'a> {
    pub(super) fn new(s: &'a App, p: &Pal, show_hints: bool, gutter: f32) -> Self {
        // Keep enclosing `sidebar-list` subscribed to async project-icon loads even on per-row hits.
        let _ = &*s.appearance_state.icons;
        let sidebar_w = *s.sidebar_w;
        let reduced_motion = *s.appearance_state.reduced_motion;
        let current_tab = if s.settings_open() { None } else { s.current_tab_str() };
        let menu_on = s.kernel.slots.get(&crate::session_menu::MENUS).on.as_ref();
        Self {
            pal_key: (p.theme, p.generation, p.dark, p.forced, p.readable, opencode_ui::readability::stamp()),
            icons_ver: (
                rune::Tracked::id(&s.appearance_state.icons),
                rune::Tracked::version(&s.appearance_state.icons),
            ),
            scale_bits: session_view::scroller::device_scale().to_bits(),
            font_epoch: rune::text::font_epoch(),
            locale_id: opencode_i18n::locale().id(),
            hover_none: session_view::style::hover_none(),
            reduced_motion,
            show_hints,
            sidebar_w,
            gutter,
            current_tab,
            menu_on,
        }
    }
}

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

#[inline]
fn stack_key<'a>(buf: &'a mut [u8; 160], overflow: &'a mut String, prefix: &str, id: &str) -> &'a str {
    let len = prefix.len().saturating_add(id.len());
    if let Some(dst) = buf.get_mut(..len) {
        dst[..prefix.len()].copy_from_slice(prefix.as_bytes());
        dst[prefix.len()..].copy_from_slice(id.as_bytes());
        if let Ok(s) = std::str::from_utf8(dst) {
            return s;
        }
    }
    overflow.clear();
    overflow.reserve(len);
    overflow.push_str(prefix);
    overflow.push_str(id);
    overflow.as_str()
}

struct RowData<'a> {
    uid: &'a str,
    tkey: &'a str,
    draft: bool,
    face: crate::view::tab_strip::Face<'a>,
    target: Target,
    marked: bool,
    active: bool,
    mark: Option<TabItemStatus>,
    muted: bool,
    has_draft: bool,
    shortcut: Option<usize>,
    sel_key: &'a str,
    highlighted: bool,
    anchor_key: &'a str,
}

#[allow(clippy::too_many_arguments)]
fn build_tab_row(
    s: &App,
    p: &Pal,
    g: &Group,
    tab_index: usize,
    ctx: RowCtx<'_>,
    d: &RowData<'_>,
    editing: Option<El>,
    combine: Option<(crate::tabs::groups::Color, bool)>,
    dragging: Option<(f32, Option<drag::LaneShift>)>,
    shift: f32,
) -> El {
    let avatar = match (d.draft, d.shortcut) {
        (true, Some(n)) => crate::view::tab_strip::draft_avatar(p, d.active, n, ctx.show_hints),
        (true, None) => icon(&crate::view::tab_strip::DRAFT_PENCIL, 16.0).color(if d.active { p.icon } else { p.icon_muted }),
        (false, _) => crate::icons::tab_badge(s, p, d.face.project, &project_or_dir(d.face.project, d.face.dir), d.shortcut, ctx.show_hints),
    };
    let status_el = if d.muted {
        Some(super::super::pins::muted_mark(p))
    } else {
        match d.mark {
            Some(m @ (TabItemStatus::Busy | TabItemStatus::Attention)) => Some(super::super::sections::status_mark(p, m)),
            Some(m @ (TabItemStatus::Unread | TabItemStatus::Failed)) if !d.active => Some(super::super::sections::status_mark(p, m)),
            _ => None,
        }
    };
    let is_editing = editing.is_some();
    let show_draft = d.has_draft && !is_editing;
    let ink = if d.highlighted || (!d.muted && d.mark.is_some()) { p.text } else { p.muted };
    let make_title = || text(d.face.title.clone()).font(UI).color(ink).grow(1.0).shrink().a11y_hidden().dir(rune::Direction::Auto);
    let title_el = match editing {
        Some(field) => row().key("title").grow(1.0).shrink().min_w(0.0).child(field),
        None if show_draft => row().key("title").grow(1.0).shrink().min_w(0.0).h(28.0).center_y().child(make_title().truncate_fade_width(TITLE_FADE / UI.size)),
        None if status_el.is_some() || ctx.hover_none => row()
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
            let available_title_w = (ctx.sidebar_w
                - super::super::INSET_START
                - super::super::INSET_END
                - ctx.gutter
                - indent
                - ROW_CHROME_W)
                .max(0.0);
            let clear_w = available_title_w - END_CLEAR - TITLE_FIT_SLACK;
            // Reserving `.pr(END_CLEAR)` alongside the same-direction check guarantees that neither
            // live narrow sidebar drags nor opposite-direction titles can ever collide with `×`.
            if !d.active
                && clear_w > 0.0
                && title_matches_ui_dir(&d.face.title)
                && rune::text::measure(&d.face.title, &[], UI, None).0 <= clear_w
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
        let close_uid = d.uid.to_owned();
        let close_btn = row()
            .key(format!("tg-close-{}", d.uid))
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

    let press_uid = d.uid.to_owned();
    let middle_uid = d.uid.to_owned();
    let dbl_target = d.target.clone();
    let ctx_target = d.target.clone();
    let hover_uid = d.uid.to_owned();
    let hover_anchor = d.anchor_key.to_owned();
    let layout_key = format!("tab:{}", d.tkey);
    let drag_tkey = d.tkey.to_owned();
    let drag_uid = d.uid.to_owned();
    let drag_gk = (g.kind != Kind::Ungrouped).then(|| g.key.clone());
    let drag_mid = g.manual_id().map(str::to_owned);
    let sel_press = d.sel_key.to_owned();
    let sel_ctx = d.sel_key.to_owned();
    let focus_uid = d.uid.to_owned();
    let focus_anchor = d.anchor_key.to_owned();

    let mut slot = row()
        .key(d.anchor_key.to_owned())
        .role("tab")
        .label(d.face.title.clone())
        .focus_selected(d.active)
        .w_full()
        .h(28.0)
        .px(8.0)
        .gap(8.0)
        .center_y()
        .radius(6.0)
        .focus_inset(p)
        .fill(if d.highlighted || dragging.is_some() { p.pressed } else if d.marked { p.hover } else { Color::TRANSPARENT })
        .hover(if d.highlighted || dragging.is_some() || d.marked { Color::TRANSPARENT } else { p.hover })
        .hover_group()
        .hover_motion(INSTANT, INSTANT)
        .motion(GLIDE)
        .transition(tab_transition(ctx.reduced_motion))
        .matched(format!("{}-{}", crate::view::tab_strip::MATCHED, d.uid))
        .on_focus_within_change(move |s: &mut App, focused, tx: &mut Tx| {
            tg::on_band_focus(s, &focus_uid, &focus_anchor, focused, tx);
        })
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
        .children(show_draft.then(|| el().key("draft-badge").size(16.0, 16.0).center().mr(18.0).child(super::super::pins::draft_mark(p))))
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
    } else if shift != 0.0 {
        slot = slot.offset(0.0, shift);
    }
    if d.muted || show_draft {
        slot = slot.description(super::super::pins::row_description(d.mark, d.muted, show_draft));
    }
    slot.on_secondary_press(move |s: &mut App, press: rune::PointerPress, tx: &mut Tx| {
        if super::super::selection::handle_context_menu(s, &sel_ctx, press, tx) {
            return;
        }
        crate::session_menu::open(s, ctx_target.clone(), press, tx);
    })
}

pub(super) fn tab_row(
    s: &App,
    p: &Pal,
    g: &Group,
    t: &crate::tabs::Tab,
    tab_index: usize,
    nav_order: &[String],
    ctx: RowCtx<'_>,
) -> El {
    let uid = t.uid_str();
    let tkey = tg::tab_key(t);
    let draft = t.is_draft();
    let face = crate::view::tab_strip::face(s, t);
    let target = crate::view::tab_strip::target(s, t);
    let marked = ctx.menu_on == Some(&target);
    let active = ctx.current_tab == Some(uid);
    let mark = crate::view::tab_strip::status(s, t);
    let muted = !draft && crate::session_menu::preferences::muted(&t.server, &t.id) && mark != Some(TabItemStatus::Busy);
    let has_draft = !draft && super::super::pins::session_has_draft(s, &t.server, &t.id, active);
    let shortcut = nav_order.iter().take(9).position(|u| u == uid).map(|i| i + 1);
    let (mut sel_buf, mut sel_ov) = ([0u8; 160], String::new());
    let sel_key = stack_key(&mut sel_buf, &mut sel_ov, "tab:", uid);
    let multi_selected = super::super::selection::is_selected(s, sel_key);
    let highlighted = active || multi_selected;
    let editing = crate::session_menu_view::field(s, p, &target, UI_MED);
    let (mut anchor_buf, mut anchor_ov) = ([0u8; 160], String::new());
    let anchor_key = stack_key(&mut anchor_buf, &mut anchor_ov, "tg-tab-", uid);

    let drag_st = &tg::state(s).drag;
    let combine = drag_st.combine_tab(&tkey);
    let dragging = drag_st.dragging_tab(&tkey);
    let shift = if dragging.is_none() { drag_st.tab_shift(&tkey) } else { 0.0 };

    let data = RowData {
        uid,
        tkey: tkey.as_str(),
        draft,
        face,
        target,
        marked,
        active,
        mark,
        muted,
        has_draft,
        shortcut,
        sel_key,
        highlighted,
        anchor_key,
    };

    if editing.is_some() || dragging.is_some() || combine.is_some() || shift != 0.0 {
        return build_tab_row(s, p, g, tab_index, ctx, &data, editing, combine, dragging, shift);
    }

    let grouped = g.kind != Kind::Ungrouped;
    let project_key = data.face.project.map(|pr| {
        (pr.id.as_str(), pr.name.as_str(), pr.directory.as_str(), pr.icon.source(&pr.id), pr.icon.color.as_str())
    });
    let mut h = DefaultHasher::new();
    (
        (ctx.pal_key, ctx.icons_ver, ctx.scale_bits, ctx.font_epoch, ctx.locale_id),
        (ctx.hover_none, ctx.reduced_motion, ctx.show_hints, ctx.sidebar_w.to_bits(), ctx.gutter.to_bits()),
        (uid, tkey.as_str(), t.server.as_str(), t.id.as_str(), draft, tab_index, grouped, grouped.then_some(g.key.as_str()), g.manual_id()),
        (active, multi_selected, marked, mark, muted, has_draft, shortcut, data.face.title.as_str(), data.face.dir, project_key),
    )
        .hash(&mut h);
    rune::memo(anchor_key, h.finish(), || build_tab_row(s, p, g, tab_index, ctx, &data, None, None, None, 0.0))
}
