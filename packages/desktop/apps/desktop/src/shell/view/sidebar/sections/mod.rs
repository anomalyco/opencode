//! Side tab sections, drawn: one list of side tabs, some under section headers (the sidebar's
//! one header look, `section_head`) anywhere in it, set 18 pt clear of neighbouring sections
//! and ungrouped tabs. With no sections it draws as the vertical `TabStrip` does (28 pt rows, 3 pt
//! apart). Selected tabs wear a quiet neutral surface and inset ring, and while any are selected a
//! small bar along the sidebar's foot counts them and offers Group (⌘G) and Clear.

mod bar;
mod header;
pub(crate) mod look;
mod menu;
pub(crate) mod preview;
mod row;

/// Manual rows use tab marks, which count detached jobs as busy. Keep unread replies
/// visible until viewed, then show the clock while only background work remains.
fn manual_mark(s: &crate::App, t: &crate::tabs::Tab, active: bool) -> (Option<rune_kit::shell::TabItemStatus>, bool) {
    use rune_kit::shell::TabItemStatus as Mark;
    let mark = crate::view::tab_strip::status(s, t);
    if mark != Some(Mark::Busy) || t.server != *s.checkout.active_untracked()
        || s.family_busy(&t.id) || s.run_expected(&t.id) || s.working_job(&t.id).is_none()
    {
        return (mark, false);
    }
    if !active && !crate::session_menu::preferences::muted(&t.server, &t.id)
        && s.session_unread(&t.server, &t.id)
    {
        let failed = s.session_untracked(&t.id).is_some_and(|info| info.outcome_str() == Some("failed"));
        return (Some(if failed { Mark::Failed } else { Mark::Unread }), false);
    }
    (mark, true)
}
#[cfg(all(not(target_arch = "wasm32"), feature = "stories"))]
mod story;

pub(crate) use header::{end_slot as head_end_slot, project_end_slot, recent as recent_header};
pub(crate) use row::session_facts;
pub(super) use row::touch_action_buckets;
pub(crate) use menu::{run_session_menu, run_tab_menu, session_add_to, tab_menu_lines};

use super::*;
use crate::tabs::sections::{self as sec, Entry, LIVE};
use opencode_i18n::t;
use opencode_ui::virtual_key::{format_u64, with_prefixed_key, with_stack_key_parts, with_u64_key};

/// The space the selection bar takes at the list's foot.
const BAR_ROOM: f32 = bar::H + 8.0;
/// Top and bottom scroll-fade feather, matching vertical `TabStrip` (`TabOverflow::VERTICAL_DEFAULT`).
const FADE: f32 = 16.0;
/// How far the list's clip reaches into the sidebar's start padding (Recent's list reaches as far).
const GUTTER: f32 = 8.0;
/// Shared list geometry from `tabs::sections::model` so drawn rows and drag hit-testing stay locked.
pub(super) use crate::tabs::sections::model::{HEAD_H, REACH, ROW_H, SLOT_H};

/// What the list moves on: the rows a slot folding, a fold or a header pushes, and the rows a
/// drag passes. Shared with Recent's list (`row_motion`).
pub(super) use super::row_motion::GLIDE;

/// A fold opening or shutting: pops out of layout immediately on collapse so sibling blocks glide
/// on `GLIDE` without a held phantom box. Recent's rows fold on it too.
use super::row_motion::fold;

/// Side tab arriving (⇧⌘T reopen, a pin, a section) or leaving: fades in or out where it is
/// (`row_motion::fade`) while its slot folds in lockstep with siblings gliding, or instant under
/// Reduce Motion.
fn tab_transition(reduced_motion: bool) -> rune::Transition {
    super::row_motion::fade(reduced_motion).hold_layout()
}

/// Applies a row's presence transition. Inside a scroll-virtualized band (`virtual_band`), mounts
/// its subtree whole and retires immediately without holding flex layout, matching `TabStrip`.
fn apply_row_transition(row: El, reduced_motion: bool, virtual_band: bool) -> El {
    if virtual_band {
        row.mount_whole().transition(rune::Transition::none())
    } else {
        row.transition(tab_transition(reduced_motion))
    }
}

/// A row in a section, in either sort: glides on `GLIDE` and fades in or out where it is
/// (or mounts whole and retires immediately when `virtual_band` is active).
pub(crate) fn row_slot(s: &App, row: El, virtual_band: bool) -> El {
    apply_row_transition(row.motion(GLIDE), *s.appearance_state.reduced_motion, virtual_band)
}

/// A section's block, in either sort: its header over its rows' group, gliding on `GLIDE`.
/// `rows` is `None` while folded, so the group wipes shut as one and the blocks below glide up.
/// When `rail` is `Some(color)`, rows indent to the leading-icon header's text spine with a 1 pt
/// vertical guide rail centered under the 16 pt icon. When `virtual_band` is active, the block
/// mounts whole and retires immediately without holding flex layout, while user-toggled folds on a
/// mounted block keep `fold`.
#[allow(clippy::too_many_arguments)]
pub(crate) fn section_block(
    s: &App,
    id: &str,
    above: f32,
    header: Option<El>,
    rows: Option<Vec<El>>,
    created: bool,
    rows_top: f32,
    rail: Option<Color>,
    virtual_band: bool,
) -> El {
    let reduced_motion = *s.appearance_state.reduced_motion;
    let block = with_prefixed_key("sec-block-", id, |k| col().key(k)).w_full().mt(above).radius(6.0).motion(GLIDE);
    let block = if virtual_band {
        block.mount_whole().transition(rune::Transition::none())
    } else {
        block.transition(block_transition(reduced_motion))
    }
    .children(header);
    let Some(rows) = rows else { return block };
    block.child(
        with_prefixed_key("sec-rows-", id, |k| rows_column(rows_top, rail).key(k))
            .children(rows)
            .motion(GLIDE)
            .transition(if created { rune::Transition::none() } else { fold(reduced_motion) }),
    )
}

/// The column a section's rows stand in, `rows_top` under its header; with a `rail`, indented
/// beside it.
fn rows_column(rows_top: f32, rail: Option<Color>) -> El {
    let rows = col().w_full().pt(rows_top);
    let Some(color) = rail else { return rows };
    rows.pl(super::section_head::GROUP_INDENT).child(
        el().key("group-rail")
            .pin(Some(super::section_head::PAD_START + 7.5), Some(4.0), None, Some(5.0 + rows_top))
            .w(1.0)
            .fill(color)
            .a11y_hidden(),
    )
}

/// Section block mounting or dissolving: holds flex layout height while collapsing so sibling rows
/// never glide on top of an exiting header/row.
fn block_transition(reduced_motion: bool) -> rune::Transition {
    if reduced_motion {
        rune::Transition::none()
    } else {
        rune::Transition::opacity()
            .springs(rune::SpringPair::new(Spring::new(0.22, 0.0), Spring::new(0.18, 0.0)))
            .hold_layout()
    }
}

/// The side tabs in sections, with `lead` (the pinned area) above them.
pub(crate) fn list(s: &App, p: &Pal, lead: Option<El>) -> El {
    let laid = sec::laid(s);
    let st = sec::state(s);
    let show_hints = crate::tab_hints::shown(s);
    // Shortcut numbers (1..=9) are only visible while Mod hints are active; skip `s.nav_order()`
    // and its `Vec` allocation/clones whenever `!show_hints`.
    let nav_order = if show_hints { s.nav_order() } else { Vec::new() };
    let style = look::section_style(s);
    let preview_on = st.drag.shows_preview() && preview::surface_open(s);
    let settling = st.drag.settling().is_some();
    let preview_frame = preview_on.then(|| preview::items_box_and_viewport(s, settling)).flatten();
    let settle_view = if settling {
        preview_frame.map(|(_, viewport)| {
            (crate::tabs::sections::model::measure(&sec::shown_items(s), style), viewport)
        })
    } else {
        None
    };
    #[cfg(not(target_arch = "wasm32"))]
    let torn_uid = (st.drag.is_gesture() || sec::torn_out(s)).then(|| s.window.tear.dragging_uid()).flatten();
    let tab_hidden = |uid: &str| {
        #[cfg(not(target_arch = "wasm32"))]
        if torn_uid == Some(uid) {
            return true;
        }
        match &settle_view {
            Some((current, viewport)) => {
                st.drag.hides_tab(uid)
                    && current.tab(uid).is_some_and(|pos| preview::in_viewport(pos.pill, *viewport))
            }
            None => preview_frame.is_some() && st.drag.hides_tab(uid),
        }
    };
    let sec_hidden = |id: &str| match &settle_view {
        Some((current, viewport)) => {
            st.drag.hides_section(id)
                && current.visual_block_span(id, style).is_some_and(|span| preview::in_viewport(span, *viewport))
        }
        None => preview_frame.is_some() && st.drag.hides_section(id),
    };
    let live = s.kernel.slots.untracked(&LIVE);
    let total_visible_tabs: usize = laid
        .entries
        .iter()
        .map(|e| match e {
            Entry::Tab(_) => 1,
            Entry::Section(sec, tabs) if !sec.collapsed => tabs.len(),
            Entry::Section(_, _) => 0,
        })
        .sum();
    let band = (!st.drag.is_active()
        && !preview_on
        && !settling
        && (laid.entries.len() > rune_kit::shell::BAND_PAST
            || total_visible_tabs > rune_kit::shell::BAND_PAST))
        .then(|| visible_band(live));
    let virtual_band = band.is_some();
    live.banded.set(virtual_band);
    let row_ctx = row::RowCtx::new(s, p, show_hints, virtual_band);
    if virtual_band {
        let _ = s.kernel.slots.get(&sec::BAND_FOCUS);
    }
    let menus = s.kernel.slots.get(&crate::session_menu::MENUS);
    let previewed = band.and_then(|_| s.previewed_tab());
    let focused_key = band.and_then(|_| live.focused_key.borrow().clone());
    let (kept_tabs, kept_headers) = if band.is_some() {
        compute_kept_focus_neighbors(s, &laid.entries, st, row_ctx.current_tab, focused_key.as_deref(), menus)
    } else {
        (Vec::new(), Vec::new())
    };
    let keep_tab = |t: &crate::tabs::Tab, idx: usize| -> bool {
        let uid = t.uid_str();
        kept_tabs.contains(&idx)
            || row_ctx.current_tab == Some(uid)
            || focused_key.as_deref() == Some(uid)
            || previewed == Some(uid)
            || menus.on.as_ref().is_some_and(|m| m.id == t.id && m.server == t.server)
            || menus.renaming().is_some_and(|r| r.id == t.id && r.server == t.server)
            || st.drag.hides_tab(uid)
    };
    // A tab drawn in another place than last time moved there outside a drag (a menu, a pin's
    // undo): it fades out and in rather than flying (`look::Place::moved`).
    let dragging = st.drag.is_active() || settling;
    let was_placed = live.places.take();
    let placed = std::cell::RefCell::new(std::collections::HashMap::with_capacity(was_placed.len()));
    let place = |uid: &str, over: bool, at: &str| {
        placed.borrow_mut().insert(uid.to_owned(), Box::<str>::from(at));
        let moved = !dragging && was_placed.get(uid).is_some_and(|was| &**was != at);
        look::Place { over, hidden: tab_hidden(uid), bare: false, moved }
    };
    let list_header = super::section_head::list_header(s, p);
    let mut items = col().key(sec::ITEMS_KEY).w_full().mt(-REACH).motion(GLIDE).on_layout_tx(|s: &mut App, r: [f32; 4], tx: &mut Tx| {
        tx.live_only();
        let live = s.kernel.slots.untracked(&LIVE);
        live.rects.borrow_mut().insert("content".into(), r);
        live.content_scroll_y.set(live.scroll_pos.get().offset[1]);
    });
    let flush_top = |items: El, run: &mut Option<(usize, f32)>| -> El {
        match run.take() {
            Some((from, h)) if h > 0.0 => {
                items.child(with_u64_key("sec-gap-", from as u64, |k| band_spacer_key(k, h)))
            }
            _ => items,
        }
    };
    // What the last entry left below its own ground: a row's slot reaches `REACH` past it.
    let entry_count = laid.entries.len();
    let mut y = 0.0_f32;
    let mut below: Option<f32> = None;
    let mut top_run: Option<(usize, f32)> = None;
    for (n, entry) in laid.entries.iter().enumerate() {
        match entry {
            Entry::Tab(i) => {
                if let Some(t) = s.tabs.get(*i) {
                    let slot_h = style.slot_h(t.uid_str(), false);
                    let in_band = band.is_none_or(|(lo, hi)| y < hi && y + slot_h > lo);
                    if in_band || n == 0 || n + 1 == entry_count || keep_tab(t, *i) {
                        items = flush_top(items, &mut top_run);
                        let uid = t.uid_str();
                        items = items.child(row::tab_row(s, p, t, *i, &nav_order, row_ctx, place(uid, false, "")));
                    } else {
                        let (from, h) = top_run.unwrap_or((n, 0.0));
                        top_run = Some((from, h + slot_h));
                    }
                    y += slot_h;
                }
                below = Some(REACH);
            }
            Entry::Section(section, tabs) => {
                let above = style.above(below);
                let trail = style.trail(section.collapsed);
                let after = laid
                    .entries
                    .get(n + 1)
                    .map_or(0.0, |next| style.after(matches!(next, Entry::Tab(_)), trail));
                let grouped = sec::model::is_group(&section.id);
                let rows_h: f32 = if section.collapsed {
                    0.0
                } else {
                    tabs.iter().filter_map(|&i| s.tabs.get(i)).map(|t| style.slot_h(t.uid_str(), grouped)).sum()
                };
                let block_top = y + above;
                let block_h = HEAD_H + if section.collapsed { 0.0 } else { REACH + rows_h };
                let total_entry_h = above + block_h + after;
                let hidden_sec = sec_hidden(&section.id);
                let created = st.naming.is_created(&section.id);
                let renaming_sec = st.naming.editing().is_some_and(|(id, _)| id == section.id);
                let focused_sec = focused_key
                    .as_deref()
                    .and_then(|k| k.strip_prefix("head:"))
                    .is_some_and(|id| id == section.id);
                let in_band = band.is_none_or(|(lo, hi)| block_top < hi && block_top + block_h > lo);
                let has_kept_tab = !section.collapsed
                    && band.is_some()
                    && tabs.iter().any(|&i| s.tabs.get(i).is_some_and(|t| keep_tab(t, i)));
                if !in_band && n != 0 && n + 1 != entry_count && !kept_headers.contains(&n) && !hidden_sec && !created && !renaming_sec && !focused_sec && !has_kept_tab {
                    let (from, h) = top_run.unwrap_or((n, 0.0));
                    top_run = Some((from, h + total_entry_h));
                    y += total_entry_h;
                    below = Some(trail);
                    continue;
                }
                items = flush_top(items, &mut top_run);
                let header = header::header(s, p, section, tabs, hidden_sec);
                let mut rows = None;
                if !section.collapsed {
                    let mut rows_out: Vec<El> = Vec::new();
                    let mut row_y = block_top + HEAD_H + REACH;
                    let mut row_run: Option<(usize, f32)> = None;
                    let flush_rows = |rows_out: &mut Vec<El>, run: &mut Option<(usize, f32)>| {
                        if let Some((from, h)) = run.take()
                            && h > 0.0
                        {
                            let mut digits = [0u8; 20];
                            let from_str = format_u64(from as u64, &mut digits);
                            rows_out.push(with_stack_key_parts(
                                &["sec-rows-gap-", section.id.as_str(), "-", from_str],
                                |k| band_spacer_key(k, h),
                            ));
                        }
                    };
                    for (j, &i) in tabs.iter().enumerate() {
                        let Some(t) = s.tabs.get(i) else { continue };
                        let slot_h = style.slot_h(t.uid_str(), grouped);
                        let row_in_band = band.is_none_or(|(lo, hi)| row_y < hi && row_y + slot_h > lo);
                        if row_in_band || keep_tab(t, i) {
                            flush_rows(&mut rows_out, &mut row_run);
                            let uid = t.uid_str();
                            rows_out.push(row::tab_row(s, p, t, i, &nav_order, row_ctx, look::Place { bare: grouped, ..place(uid, created, &section.id) }));
                        } else {
                            let (from, h) = row_run.unwrap_or((j, 0.0));
                            row_run = Some((from, h + slot_h));
                        }
                        row_y += slot_h;
                    }
                    flush_rows(&mut rows_out, &mut row_run);
                    rows = Some(rows_out);
                }
                let rail = grouped.then_some(p.border_muted);
                let mut block = section_block(s, &section.id, above, Some(header), rows, created, REACH, rail, virtual_band);
                // Vertical spacing matches `model::measure` so overlay drag stays locked.
                if after > 0.0 {
                    block = block.mb(after);
                }
                below = Some(trail);
                y += total_entry_h;
                block = if hidden_sec {
                    block.opacity(0.0).opacity_motion(Spring::NONE).offset(0.0, 0.0).offset_motion(rune::Anim::INSTANT).motion_intent(rune::MotionIntent::CUT)
                } else {
                    block.opacity(1.0).opacity_motion(Spring::NONE).offset(0.0, st.drag.block_shift(&section.id)).motion_intent(rune::MotionIntent::CUT)
                };
                items = items.child(block);
            }
        }
    }
    items = flush_top(items, &mut top_run);
    live.places.replace(placed.into_inner());
    if let Some(shifts) = st.drag.shifts()
        && let Some(ey) = shifts.end_line
    {
        // Grouped by project, a tab at the end lands in a group, among its indented rows.
        let grouped = laid.entries.iter().any(|e| matches!(e, Entry::Section(sec, _) if sec::model::is_group(&sec.id)));
        let start = if grouped { 8.0 + super::section_head::GROUP_INDENT } else { 8.0 };
        items = items.child(
            el().key("sections-end-drop")
                .pin(Some(start), Some(ey - 1.0), Some(8.0), None)
                .h(2.0)
                .radius(1.0)
                .fill(p.accent.alpha(0.8))
                .raise()
                .a11y_hidden(),
        );
    }
    let picked = !st.selection.is_empty();
    let content = col()
        .key("sidebar-sections")
        .role("tablist")
        .label_static(t!("settings.general.row.interfaceMode.side"))
        .focus_group()
        .landmark_entry()
        .w_full()
        .pb(if picked { BAR_ROOM } else { FADE })
        .motion(Spring::NONE)
        .children(lead)
        .child(list_header)
        .child(items);
    let scroll_pos = live.scroll_pos.clone();
    let [top_fade, bot_fade] = scroll_fades(std::rc::Rc::as_ptr(&scroll_pos).addr());
    let (top_cb, bot_cb) = (top_fade.clone(), bot_fade.clone());
    let viewport = col()
        .grow(1.0)
        .shrink()
        .min_h(0.0)
        .ml(-GUTTER)
        .focus_inset(p)
        .scroll_margin(FADE)
        .drawn_rect_into(&live.scroll_rect)
        .on_layout_tx(|s: &mut App, r: [f32; 4], tx: &mut Tx| {
            tx.live_only();
            s.strip_laid_out(r);
        })
        .on_wheel(|s: &mut App, _, tx: &mut Tx| {
            s.preview_scroll_wheel(tx);
            false
        })
        .on_pointer_move_local(|s: &mut App, p: rune::PointerEvent, tx: &mut Tx| {
            s.preview_pointer_moved([p.window_x, p.window_y], tx);
        })
        .on_scroll_offset(move |at| {
            scroll_pos.set(at);
            let top_dist = if at.max[1] > 0.0 { at.offset[1] } else { 0.0 };
            let bot_dist = if at.max[1] > 0.0 { at.max[1] - at.offset[1] } else { 0.0 };
            top_cb.set(fade_height_frac(top_dist));
            bot_cb.set(fade_height_frac(bot_dist));
        });
    let scroll = session_view::scroller::scroller(sec::SCROLL_KEY)
        .bar(session_view::scroller::Bar::Hidden)
        .build::<App>(p, viewport, col().key("gutter").w_full().pl(GUTTER).child(content));
    // Stationary edge-pinned gradient overlays over `p.bg_deep` replace `ScrollFade::feather`
    // so vertical tab scrolling stays in the main render pass with zero offscreen `Kind::Layer`.
    // `live_h_frac` scales each scrim's height proportionally to hidden scroll distance (`0..=FADE`).
    let clear = p.bg_deep.alpha(0.0);
    let top_scrim = el()
        .key("sections-fade-top")
        .pin(Some(-GUTTER), Some(0.0), Some(0.0), None)
        .h(FADE)
        .origin(0.5, 0.0)
        .linear_gradient(std::f32::consts::PI, [(0.0, p.bg_deep), (1.0, clear)])
        .live_h_frac(&top_fade)
        .inert()
        .a11y_hidden();
    let bot_scrim = el()
        .key("sections-fade-bottom")
        .pin(Some(-GUTTER), None, Some(0.0), Some(0.0))
        .h(FADE)
        .origin(0.5, 1.0)
        .linear_gradient(0.0, [(0.0, p.bg_deep), (1.0, clear)])
        .live_h_frac(&bot_fade)
        .inert()
        .a11y_hidden();
    let frame = col()
        .key("sidebar-sections-frame")
        .w_full()
        .grow(1.0)
        .shrink()
        .min_h(0.0)
        .child(scroll)
        .child(top_scrim)
        .child(bot_scrim);
    col().key("sidebar-sections-list").w_full().grow(1.0).shrink().min_h(0.0).child(frame).children(picked.then(|| bar::bar(s, p)))
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum FocusSlot {
    Tab(usize),
    Header(usize),
}

/// Computes the tab and section-header indices that must stay mounted across band boundaries so
/// keyboard navigation (`Tab`, `Shift+Tab`, arrows) from any focused, active, first, last, or
/// renaming logical entry never skips an intervening logical row.
fn compute_kept_focus_neighbors(
    s: &App,
    entries: &[Entry],
    st: &sec::SectionsState,
    current_tab: Option<&str>,
    focused_key: Option<&str>,
    menus: &crate::session_menu::Menus,
) -> (Vec<usize>, Vec<usize>) {
    let mut order = Vec::with_capacity(entries.len());
    for (n, entry) in entries.iter().enumerate() {
        match entry {
            Entry::Tab(i) if s.tabs.get(*i).is_some() => order.push(FocusSlot::Tab(*i)),
            Entry::Tab(_) => {}
            Entry::Section(sec, tabs) => {
                order.push(FocusSlot::Header(n));
                if !sec.collapsed {
                    for &i in tabs {
                        if s.tabs.get(i).is_some() {
                            order.push(FocusSlot::Tab(i));
                        }
                    }
                }
            }
        }
    }
    if order.is_empty() {
        return (Vec::new(), Vec::new());
    }
    let last = order.len() - 1;
    let (mut kept_tabs, mut kept_headers) = (Vec::new(), Vec::new());
    let mut keep_neighbors = |pos: usize| {
        for p in [pos.saturating_sub(1), pos, (pos + 1).min(last)] {
            match order[p] {
                FocusSlot::Tab(idx) if !kept_tabs.contains(&idx) => kept_tabs.push(idx),
                FocusSlot::Header(n) if !kept_headers.contains(&n) => kept_headers.push(n),
                _ => {}
            }
        }
    };
    keep_neighbors(0);
    keep_neighbors(last);
    let focused_head = focused_key.and_then(|k| k.strip_prefix("head:"));
    for (pos, slot) in order.iter().enumerate() {
        let anchor = match *slot {
            FocusSlot::Header(n) => matches!(
                &entries[n],
                Entry::Section(sec, _)
                    if focused_head == Some(sec.id.as_str())
                        || st.naming.editing().is_some_and(|(id, _)| id == sec.id)
                        || st.naming.is_created(&sec.id)
            ),
            FocusSlot::Tab(idx) => s.tabs.get(idx).is_some_and(|t| {
                let uid = t.uid_str();
                focused_key == Some(uid)
                    || current_tab == Some(uid)
                    || menus.on.as_ref().is_some_and(|m| m.id == t.id && m.server == t.server)
                    || menus.renaming().is_some_and(|r| r.id == t.id && r.server == t.server)
            }),
        };
        if anchor {
            keep_neighbors(pos);
        }
    }
    (kept_tabs, kept_headers)
}

/// Quantized visible Y span `[lo, hi)` in `sec::ITEMS_KEY` points (`6 * SLOT_H` step and
/// overscan), subscribed via `window_layout_with` so scrolling inside a step skips view
/// rebuilds while crossing a step boundary shifts the mounted window.
fn visible_band(live: &sec::Live) -> (f32, f32) {
    const STEP: f32 = SLOT_H * 6.0;
    const OVERSCAN: f32 = SLOT_H * 6.0;
    const FALLBACK_VP: f32 = 1200.0;
    let vp_top = rune::memo::window_layout_with(sec::SCROLL_KEY, |r| r[1].round() as i32);
    let band = match vp_top {
        Some(top) => {
            let top_f = top as f32;
            rune::memo::window_layout_with(sec::ITEMS_KEY, move |r| {
                let scroll_y = (top_f - r[1]).max(0.0);
                (scroll_y / STEP).floor() as i32
            })
            .unwrap_or_else(|| (live.scroll_pos.get().offset[1].max(0.0) / STEP).floor() as i32)
        }
        None => (live.scroll_pos.get().offset[1].max(0.0) / STEP).floor() as i32,
    };
    let vp_h = rune::memo::layout_with(sec::SCROLL_KEY, |r| (r[3] / STEP).ceil() as i32)
        .map(|steps| steps.max(1) as f32 * STEP)
        .unwrap_or_else(|| {
            let h = live.scroll_rect.get()[3];
            if h > 0.0 { h } else { FALLBACK_VP }
        });
    let band_start = (band.max(0) as f32) * STEP;
    ((band_start - OVERSCAN).max(0.0), band_start + STEP + vp_h + OVERSCAN)
}

/// [`visible_band`] for another scroller: the quantized span `[lo, hi)` of `items_key`'s points
/// that `scroll_key` shows, plus overscan. Recent's list skips rows outside it as side tabs do.
pub(crate) fn scroll_band(scroll_key: &'static str, items_key: &'static str) -> (f32, f32) {
    const STEP: f32 = SLOT_H * 6.0;
    const OVERSCAN: f32 = SLOT_H * 6.0;
    let band = rune::memo::window_layout_with(scroll_key, |r| r[1].round() as i32)
        .and_then(|top| {
            let top_f = top as f32;
            rune::memo::window_layout_with(items_key, move |r| ((top_f - r[1]).max(0.0) / STEP).floor() as i32)
        })
        .unwrap_or(0);
    let vp_h = rune::memo::layout_with(scroll_key, |r| (r[3] / STEP).ceil() as i32).map_or(1200.0, |steps| steps.max(1) as f32 * STEP);
    let band_start = (band.max(0) as f32) * STEP;
    ((band_start - OVERSCAN).max(0.0), band_start + STEP + vp_h + OVERSCAN)
}

fn band_spacer_key(key: &str, h: f32) -> El {
    el().key(key)
        .w_full()
        .h(h)
        .motion(Spring::NONE)
        .transition(rune::Transition::none())
        .motion_intent(rune::MotionIntent::CUT)
        .a11y_hidden()
}

pub(crate) fn band_spacer(key: String, h: f32) -> El {
    band_spacer_key(&key, h)
}

/// Height fraction (`0.0..=1.0`) matching `ScrollFade::feather`'s partial-scroll height ramp;
/// omits the scrim completely when `dist <= 0.5 pt`.
#[inline]
fn fade_height_frac(dist: f32) -> f32 {
    if dist <= 0.5 { 0.0 } else { (dist / FADE).clamp(0.0, 1.0) }
}

/// Bounded per-window `Live<f32>` pair driving top/bottom edge scrim height fraction.
fn scroll_fades(key: usize) -> [rune::Live<f32>; 2] {
    const CAP: usize = 32;
    thread_local! {
        static FADES: std::cell::RefCell<Vec<(usize, [rune::Live<f32>; 2])>> = const { std::cell::RefCell::new(Vec::new()) };
    }
    FADES.with_borrow_mut(|entries| {
        if let Some((_, pair)) = entries.iter().find(|(k, _)| *k == key) {
            return pair.clone();
        }
        if entries.len() >= CAP {
            entries.remove(0);
        }
        let pair = [rune::Live::new(0.0), rune::Live::new(0.0)];
        entries.push((key, pair.clone()));
        pair
    })
}
