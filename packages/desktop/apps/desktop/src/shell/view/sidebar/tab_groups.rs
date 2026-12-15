//! Grouped side tabs view (`packages/app/src/shell/titlebar/tab-groups-ui.tsx`, `tab-groups.css`,
//! #64407): inline filter + grouping menu (`controls`), collapsible colored group headers, RTL-safe
//! colored rails, direct tab rows (no shared-`TabDragState` cross-group bleed, no 0-height first-frame
//! collapse), full 4-intent drag indicators/shifts, and horizontal tear-out support.

use rune_kit::shell::TabOrientation;

use super::*;
use crate::popup::{self, Item, Menu, MenuButton as _};
use crate::tabs::groups::{self as tg, Color as Hue, Group, Kind, Mode, RenameEvent, drag};
use opencode_i18n::t;

pub(crate) mod look;
pub(crate) mod preview;
mod row;
use look::{color_label, tint};
use row::{RowCtx, tab_row};

pub(super) const CHIP: TextStyle = TextStyle::new(12.0, 500.0).lh(16.0).tracking(-0.04);
pub(super) const COUNT: TextStyle = TextStyle::new(11.0, 400.0).lh(16.0);
const MENU_TRIGGER: &str = "tab-groups-menu";
/// The list's edge feather and scroll padding (`titlebar.css`: `--vertical-tabs-fade-*`, `scroll-padding-block: 16px`).
const FADE: f32 = 16.0;
const GLIDE: Spring = Spring::new(0.22, 0.0);
const HEAD_H: f32 = 26.0;
const ROW_H: f32 = 28.0;
const ROW_GAP: f32 = 2.0;
const PITCH: f32 = ROW_H + ROW_GAP;
const GROUP_MT: f32 = 4.0;

fn clear_filter(s: &mut App) {
    let filter = &mut s.kernel.slots.get_mut(&tg::TAB_GROUPS).filter;
    *filter = rune::TextEdit::new("");
    filter.focused = true;
}

pub(super) fn hide_for_overlay(node: El) -> El {
    node.opacity(0.0).opacity_motion(Spring::NONE).offset(0.0, 0.0).offset_motion(rune::Anim::INSTANT).motion_intent(rune::MotionIntent::CUT)
}

pub(super) fn record_rect(s: &App, key: &str, r: [f32; 4], tx: &mut Tx) {
    tx.live_only();
    s.kernel.slots.untracked(&tg::LAYOUT).rects.borrow_mut().insert(key.to_owned(), r);
}

/// Filter field and automatic grouping menu above the side tabs (`VerticalTabGroupsControls`).
pub(super) fn controls(s: &App, p: &Pal) -> El {
    let st = tg::state(s);
    let placeholder = t!("tabs.groups.filter.placeholder");
    let input = session_view::style::field(&st.filter, UI)
        .key("tab-groups-filter-input").label(placeholder).spellcheck(false).single_line()
        .grow(1.0).shrink().min_w(0.0).color(p.text).placeholder(placeholder, p.faint)
        .caret(p.text, p.selection).selection_style(p.field_selection)
        .on_edit(|s: &mut App| &mut s.kernel.slots.get_mut(&tg::TAB_GROUPS).filter)
        .on_input_key(|s: &mut App, ev, tx| {
            if ev.key != Key::Escape { return false; }
            tx.instant();
            if tg::state(s).filter.text.is_empty() { tx.blur(); } else { clear_filter(s); }
            true
        });
    let mut tail = Vec::with_capacity(2);
    if !st.filter.text.is_empty() {
        tail.push(
            super::super::home::projects::icon_button(p, "tab-groups-filter-clear", t!("common.clear"), &ic::CLOSE, false).on_press(|s: &mut App, tx: &mut Tx| {
                tx.instant();
                clear_filter(s);
                tx.focus("tab-groups-filter-input", false);
            }),
        );
    }
    let open = s.popup.open_at(MENU_TRIGGER);
    let menu = super::super::home::projects::icon_button(p, MENU_TRIGGER, t!("tabs.groups.menu"), &ic::OUTLINE_SLIDERS, open)
        .menu_button(MENU_TRIGGER, open_grouping_menu);
    tail.push(if open { menu } else { menu.help(t!("tabs.groups.menu")) });
    look::filter(s, p, input, tail)
}

fn open_grouping_menu(s: &mut App, tx: &mut Tx) {
    let menu = grouping_menu(s);
    popup::open_drawn(s, menu, MENU_TRIGGER.to_owned(), tx, pick_grouping);
}

/// Group by None, Server or Project, and New group while ungrouped.
fn grouping_menu(s: &App) -> Menu {
    let mode = tg::state(s).doc.mode;
    let label = |m: Mode| match m {
        Mode::None => t!("tabs.groups.mode.none"),
        Mode::Server => t!("tabs.groups.mode.server"),
        Mode::Project => t!("tabs.groups.mode.project"),
    };
    let mut menu = Mode::ALL.into_iter().fold(
        Menu::new(t!("tabs.groups.menu")).min_width(168.0).gap(4.0).group(t!("tabs.groups.groupBy")),
        |m, x| m.item(Item::new(format!("mode:{}", x.name()), label(x)).checked(x == mode)),
    );
    if tg::effective_mode(s) == Mode::None {
        menu = menu.separator().item(Item::new("new", t!("tabs.groups.new")).icon(&ic::PLUS));
    }
    menu
}

fn pick_grouping(s: &mut App, picked: Option<&str>, tx: &mut Tx) {
    tx.instant();
    match picked {
        Some("new") => {
            if let Some(uid) = tg::create(s, None) {
                tg::reveal_tab(s, &uid, tx);
            }
        }
        Some(id) => {
            if let Some(m) = id.strip_prefix("mode:").map(|m| Mode::parse(Some(m))) {
                tg::set_mode(s, m);
            }
        }
        None => {}
    }
}

/// Grouped side tabs list; falls back to the plain `tab_strip` when ungrouped and unfiltered.
pub(super) fn list(s: &App, p: &Pal) -> El {
    let items = tg::metas(s);
    match tg::groups(s, &items) {
        None => crate::view::tab_strip::tab_strip(s, p, "tabs", TabOrientation::Vertical, None, None),
        Some(groups) => {
            // Share the exact visible-order helper with `App::nav_order()` without recomputing `metas`
            // and `groups` a second time.
            let shortcuts = crate::tabs::strip_motion::without_closing(s, tg::visible_uids_from(s, &groups));
            let show_hints = crate::tab_hints::shown(s);
            let gutter = opencode_ui::scroller::gutter("tab-groups-scroll");
            let row_ctx = RowCtx::new(s, p, show_hints, gutter);
            let st = tg::state(s);
            let mut sections = col()
                .key("tab-groups")
                .w_full()
                .motion(GLIDE)
                .on_layout_tx(|s: &mut App, r: [f32; 4], tx: &mut Tx| {
                    record_rect(s, "list", r, tx);
                    s.strip_laid_out(r);
                });
            let total_visible_tabs: usize = groups.iter().map(|g| g.visible.len()).sum();
            let band = (!st.drag.active() && total_visible_tabs > rune_kit::shell::BAND_PAST)
                .then(visible_band);
            let menus = s.kernel.slots.get(&crate::session_menu::MENUS);
            let previewed = band.and_then(|_| s.previewed_tab());
            let focused_uid = band.and_then(|_| s.kernel.slots.untracked(&tg::LAYOUT).focused_uid.borrow().clone());
            let (first_tab, last_tab) = if band.is_some() {
                let mut vis = groups.iter().flat_map(|g| g.visible.iter().copied());
                let first = vis.next();
                let last = vis.last().or(first);
                (first, last)
            } else {
                (None, None)
            };
            let band_ctx = BandCtx {
                band,
                first_tab,
                last_tab,
                focused_uid: focused_uid.as_deref(),
                previewed,
                menus,
            };
            let mut y = 0.0_f32;
            for (n, g) in groups.iter().enumerate() {
                let first = n == 0;
                let grouped = g.kind != Kind::Ungrouped;
                let mt = if grouped && !first { GROUP_MT } else { 0.0 };
                let section_top = y + mt;
                let rows_top = section_top + if grouped { HEAD_H + ROW_GAP } else { 0.0 };
                sections = sections.child(section(s, p, g, first, rows_top, &shortcuts, row_ctx, &band_ctx));
                let vis_count = g.visible.iter().filter(|&&idx| s.tabs.get(idx).is_some()).count();
                let rows_h = if vis_count == 0 {
                    0.0
                } else {
                    vis_count as f32 * ROW_H + (vis_count - 1) as f32 * ROW_GAP
                };
                let section_h = if grouped {
                    HEAD_H + if rows_h > 0.0 { ROW_GAP + rows_h } else { 0.0 }
                } else {
                    rows_h
                };
                y = section_top + section_h;
            }
            if let Some(drag::Indicator::Line { visual_y, indented, color, .. }) = st.drag.indicator() {
                let line_color = color.map_or(p.interactive, |c| tint(c, p.dark).rail);
                let inset = if *indented { 16.0 } else { 0.0 };
                sections = sections.child(
                    el().key("tab-groups-drop")
                        .pin(Some(inset), Some(*visual_y - 1.0), Some(0.0), None)
                        .h(2.0)
                        .radius(1.0)
                        .fill(line_color)
                        .raise()
                        .a11y_hidden(),
                );
            }
            // `titlebar.css`'s vertical tabs: stationary edge-pinned gradient scrims over `p.bg_deep`
            // feather each edge proportionally to what is scrolled past it (up to 16 pt) without
            // isolating the scroller into an offscreen `Kind::Layer`; keyboard reveals stop clear of it.
            let [top_fade, bot_fade] = scroll_fades(s.kernel.slots.cell_id(&tg::LAYOUT));
            let (top_cb, bot_cb) = (top_fade.clone(), bot_fade.clone());
            let viewport = col()
                .grow(1.0)
                .shrink()
                .min_h(0.0)
                .focus_inset(p)
                .scroll_margin(FADE)
                .on_wheel(|s: &mut App, _, tx: &mut Tx| {
                    s.preview_scroll_wheel(tx);
                    false
                })
                .on_pointer_move_local(|s: &mut App, p: rune::PointerEvent, tx: &mut Tx| {
                    s.preview_pointer_moved([p.window_x, p.window_y], tx);
                })
                .on_scroll_offset(move |at| {
                    let top_dist = if at.max[1] > 0.0 { at.offset[1] } else { 0.0 };
                    let bot_dist = if at.max[1] > 0.0 { at.max[1] - at.offset[1] } else { 0.0 };
                    top_cb.set(fade_height_frac(top_dist));
                    bot_cb.set(fade_height_frac(bot_dist));
                })
                .chain_scroll_offset(crate::view::tab_preview::watch_scroll(s, crate::view::tab_preview::ScrollSurface::TabGroups));
            let scroll = session_view::scroller::scroller("tab-groups-scroll").build::<App>(p, viewport, sections);
            let clear = p.bg_deep.alpha(0.0);
            let top_scrim = el()
                .key("tab-groups-fade-top")
                .pin(Some(0.0), Some(0.0), Some(gutter), None)
                .h(FADE)
                .origin(0.5, 0.0)
                .linear_gradient(std::f32::consts::PI, [(0.0, p.bg_deep), (1.0, clear)])
                .live_h_frac(&top_fade)
                .inert()
                .a11y_hidden();
            let bot_scrim = el()
                .key("tab-groups-fade-bottom")
                .pin(Some(0.0), None, Some(gutter), Some(0.0))
                .h(FADE)
                .origin(0.5, 1.0)
                .linear_gradient(0.0, [(0.0, p.bg_deep), (1.0, clear)])
                .live_h_frac(&bot_fade)
                .inert()
                .a11y_hidden();
            col()
                .key("tab-groups-frame")
                .w_full()
                .grow(1.0)
                .shrink()
                .min_h(0.0)
                .child(scroll)
                .child(top_scrim)
                .child(bot_scrim)
        }
    }
}

struct BandCtx<'a> {
    band: Option<(f32, f32)>,
    first_tab: Option<usize>,
    last_tab: Option<usize>,
    focused_uid: Option<&'a str>,
    previewed: Option<&'a str>,
    menus: &'a crate::session_menu::Menus,
}

impl BandCtx<'_> {
    fn keep_tab(&self, tab: &crate::tabs::Tab, idx: usize, current_tab: Option<&str>) -> bool {
        let uid = tab.uid_str();
        Some(idx) == self.first_tab
            || Some(idx) == self.last_tab
            || current_tab == Some(uid)
            || self.focused_uid == Some(uid)
            || self.previewed == Some(uid)
            || self.menus.on.as_ref().is_some_and(|m| m.id == tab.id && m.server == tab.server)
            || self.menus.renaming().is_some_and(|r| r.id == tab.id && r.server == tab.server)
    }
}

/// Quantized visible Y span `[lo, hi)` in `"tab-groups"` points (`6 * PITCH` step and overscan),
/// subscribed via `window_layout_with` so scrolling inside a step skips view rebuilds.
fn visible_band() -> (f32, f32) {
    const STEP: f32 = PITCH * 6.0;
    const OVERSCAN: f32 = PITCH * 6.0;
    const FALLBACK_VP: f32 = 1200.0;
    let vp_top = rune::memo::window_layout_with("tab-groups-scroll", |r| r[1].round() as i32);
    let band = match vp_top {
        Some(top) => {
            let top_f = top as f32;
            rune::memo::window_layout_with("tab-groups", move |r| {
                let scroll_y = (top_f - r[1]).max(0.0);
                (scroll_y / STEP).floor() as i32
            })
            .unwrap_or(0)
        }
        None => 0,
    };
    let vp_h = rune::memo::layout_with("tab-groups-scroll", |r| (r[3] / STEP).ceil() as i32)
        .map(|steps| steps.max(1) as f32 * STEP)
        .unwrap_or(FALLBACK_VP);
    let band_start = (band.max(0) as f32) * STEP;
    ((band_start - OVERSCAN).max(0.0), band_start + STEP + vp_h + OVERSCAN)
}

#[allow(clippy::too_many_arguments)]
fn section(
    s: &App,
    p: &Pal,
    g: &Group,
    first: bool,
    rows_top: f32,
    nav_order: &[String],
    row_ctx: RowCtx<'_>,
    band_ctx: &BandCtx<'_>,
) -> El {
    let key = g.key.clone();
    let layout_key = format!("section:{key}");
    let grouped = g.kind != Kind::Ungrouped;
    let mut c = col()
        .key(format!("tg-{key}"))
        .w_full()
        .gap(ROW_GAP)
        .motion(GLIDE)
        .transition(block_transition(*s.appearance_state.reduced_motion))
        .on_layout_tx(move |s: &mut App, r: [f32; 4], tx: &mut Tx| record_rect(s, &layout_key, r, tx));
    if grouped {
        c = c.role("group").label(g.name.clone());
    }
    if grouped && !first {
        c = c.mt(GROUP_MT);
    }
    if grouped {
        c = c.child(header(s, p, g));
    }
    if !g.visible.is_empty() {
        let mut rows = col()
            .key(format!("tg-rows-{key}"))
            .role("tablist")
            .label(if grouped { g.name.clone() } else { t!("settings.general.row.interfaceMode.side").to_owned() })
            .w_full()
            .gap(ROW_GAP)
            .motion(GLIDE);
        let mut run: Option<(usize, usize)> = None;
        let flush_run = |rows: El, run: &mut Option<(usize, usize)>| -> El {
            let Some((from, count)) = run.take() else { return rows };
            let spacer_h = count as f32 * ROW_H + count.saturating_sub(1) as f32 * ROW_GAP;
            rows.child(
                el().key(format!("tg-gap-{key}-{from}"))
                    .w_full()
                    .h(spacer_h)
                    .motion(Spring::NONE)
                    .transition(rune::Transition::none())
                    .motion_intent(rune::MotionIntent::CUT)
                    .a11y_hidden(),
            )
        };
        let mut row_pos = 0usize;
        for &idx in &g.visible {
            let Some(tab) = s.tabs.get(idx) else { continue };
            let row_y = rows_top + row_pos as f32 * PITCH;
            let in_band = band_ctx.band.is_none_or(|(lo, hi)| row_y < hi && row_y + ROW_H > lo);
            if in_band || band_ctx.keep_tab(tab, idx, row_ctx.current_tab) {
                rows = flush_run(rows, &mut run);
                rows = rows.child(tab_row(s, p, g, tab, idx, nav_order, row_ctx));
            } else {
                let (from, count) = run.unwrap_or((row_pos, 0));
                run = Some((from, count + 1));
            }
            row_pos += 1;
        }
        rows = flush_run(rows, &mut run);
        c = if grouped {
            // Logical start rail (`pin(Some(8.0), ...)`) so RTL mirrors automatically.
            let rail = el()
                .key("rail")
                .pin(Some(8.0), Some(3.0), None, Some(5.0))
                .w(1.5)
                .radius(1.0)
                .fill(look::label(s, p, g).rail)
                .a11y_hidden();
            c.child(col().key("items").w_full().pl(16.0).motion(GLIDE).child(rail).child(rows))
        } else {
            c.child(rows)
        };
    }
    let drag_st = &tg::state(s).drag;
    if let Some(dy) = drag_st.dragging_group(&key) {
        return if preview::has_overlay_box(s) { hide_for_overlay(c) } else { c.raise().opacity(0.9).offset(0.0, dy).offset_motion(rune::Anim::INSTANT) };
    }
    let shift = drag_st.group_shift(&key);
    if shift != 0.0 {
        c = c.offset(0.0, shift);
    }
    c
}

fn header(s: &App, p: &Pal, g: &Group) -> El {
    let ink = tint(g.color, p.dark);
    let look = look::label(s, p, g);
    let st = tg::state(s);
    let label_el: El = match st.rename.editing(&g.key) {
        Some(edit) => session_view::style::field(edit, CHIP)
            .key("tab-group-name")
            .label(t!("tabs.groups.name.placeholder"))
            .single_line()
            .grow(1.0)
            .shrink()
            .min_w(0.0)
            .color(look.fg)
            .placeholder(if g.default_name.is_empty() { t!("tabs.groups.name.placeholder").to_owned() } else { g.default_name.clone() }, p.faint)
            .caret(look.fg, p.selection)
            .selection_style(p.field_selection)
            .on_edit_opt(|s: &mut App| match &mut s.kernel.slots.get_mut(&tg::TAB_GROUPS).rename {
                tg::Rename::Arming { field, .. } | tg::Rename::Editing { field, .. } => Some(field),
                tg::Rename::Idle => None,
            })
            .on_input_change(|s: &mut App, tx: &mut Tx| tg::rename_step(s, RenameEvent::Typed, tx))
            .on_input_key(|s: &mut App, ev, tx| {
                if !matches!(ev.key, Key::Escape | Key::Enter) {
                    return false;
                }
                tg::rename_step(s, RenameEvent::Done, tx);
                tx.blur();
                true
            }),
        None => text(g.name.clone()).font(CHIP).color(look.fg).shrink().truncate().dir(rune::Direction::Auto),
    };
    let chip = look::chip(&look, label_el);
    let count = g.all.len();
    let collapsed = g.collapsed;
    let chevron = icon(&ic::CHEVRON_DOWN, 16.0).key("chevron").color(p.icon_muted).icon_rotation(if collapsed { -std::f32::consts::FRAC_PI_2 } else { 0.0 }).mirror_in_rtl();
    let (press_key, drag_key, layout_key) = (g.key.clone(), g.key.clone(), format!("header:{}", g.key));
    let a11y_label = if collapsed && count > 0 { format!("{} ({count})", g.name) } else { g.name.clone() };
    let mut toggle = row()
        .key("toggle")
        .role("button")
        .label(a11y_label)
        .expanded(!collapsed)
        .grow(1.0)
        .shrink()
        .min_w(0.0)
        .h_full()
        .gap(6.0)
        .center_y()
        .radius(6.0)
        .focus_inset(p)
        .on_press(move |s: &mut App, tx: &mut Tx| tg::header_press(s, &press_key, tx))
        .on_drag(move |s: &mut App, d: &mut Drag, tx: &mut Tx| header_drag(s, &drag_key, d, tx))
        .child(chip);
    if collapsed && count > 0 {
        toggle = toggle.child(text(count.to_string()).key("count").font(COUNT).color(p.faint));
    }
    toggle = toggle.child(spacer()).child(if collapsed { chevron } else { chevron.group_opacity(0.0, 1.0) });
    let menu_key = format!("tg-menu-{}", g.key);
    let open = s.popup.open_at(&menu_key);
    let (trigger_key, group_key, ctx_key) = (menu_key.clone(), g.key.clone(), g.key.clone());
    let dots = super::super::home::projects::icon_button(p, &menu_key, t!("common.moreOptions"), &ic::OUTLINE_DOTS, open)
        .menu_button(menu_key.clone(), move |s: &mut App, tx: &mut Tx| open_group_menu(s, &group_key, trigger_key.clone().into(), tx));
    let joining = st.drag.join_group_key() == Some(g.key.as_str());
    let mut head = row()
        .key(format!("tg-head-{}", g.key))
        .w_full()
        .h(26.0)
        .pr(4.0)
        .gap(6.0)
        .center_y()
        .radius(6.0)
        .hover_group()
        .on_layout_tx(move |s: &mut App, r: [f32; 4], tx: &mut Tx| record_rect(s, &layout_key, r, tx))
        .on_secondary_press(move |s: &mut App, press: rune::PointerPress, tx: &mut Tx| open_group_menu(s, &ctx_key, press.into(), tx))
        .child(toggle)
        .child(if open { dots } else { session_view::style::hover_reveal(dots) });
    if joining {
        head = head.fill(ink.bg).box_shadow(Pal::ring_in(ink.rail));
    }
    let shift = st.drag.header_shift(&g.key);
    if shift != 0.0 {
        head = head.offset(0.0, shift);
    }
    head
}

/// Height fraction (`0.0..=1.0`) matching `ScrollFade::feather`'s partial-scroll height ramp;
/// omits the scrim completely when `dist <= 0.5 pt`.
#[inline]
fn fade_height_frac(dist: f32) -> f32 {
    if dist <= 0.5 { 0.0 } else { (dist / FADE).clamp(0.0, 1.0) }
}

/// Bounded per-window `Live<f32>` pair driving top/bottom edge scrim height fraction.
fn scroll_fades(key: u64) -> [rune::Live<f32>; 2] {
    const CAP: usize = 32;
    thread_local! {
        static FADES: std::cell::RefCell<Vec<(u64, [rune::Live<f32>; 2])>> = const { std::cell::RefCell::new(Vec::new()) };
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


fn open_group_menu(s: &mut App, key: &str, at: rune::PopupAnchor, tx: &mut Tx) {
    let items = tg::metas(s);
    let Some(g) = tg::groups(s, &items).into_iter().flatten().find(|g| g.key == key) else { return };
    let colors = tg::model::AUTO_COLORS.into_iter().fold(Menu::new(t!("tabs.groups.color")), |m, c| {
        m.item(Item::new(format!("color:{}", c.name()), color_label(c)).checked(c == g.color))
    });
    let mut menu = Menu::new(g.name.clone())
        .min_width(192.0)
        .item(Item::new("rename", t!("common.rename")))
        .submenu("color", t!("tabs.groups.color"), colors);
    if g.manual_id().is_some() || !g.all.is_empty() {
        menu = menu.separator();
    }
    if g.manual_id().is_some() {
        menu = menu.item(Item::new("ungroup", t!("tabs.groups.ungroup")));
    }
    if !g.all.is_empty() {
        menu = menu.item(Item::new("close", t!("tabs.groups.closeGroup")));
    }
    tx.instant();
    let (key, name, manual) = (g.key.clone(), g.name.clone(), g.manual_id().map(str::to_owned));
    popup::open(s, menu, at, tx, move |s: &mut App, picked, tx| {
        tx.instant();
        match picked {
            Some("rename") => tg::rename_step(s, RenameEvent::Start { group: &key, name: &name }, tx),
            Some("ungroup") => {
                if let Some(id) = &manual {
                    tg::ungroup(s, id);
                }
            }
            Some("close") => tg::close(s, &key, tx),
            Some(id) if id == "new" || id.starts_with("mode:") => pick_grouping(s, picked, tx),
            Some(id) => {
                if let Some(c) = id.strip_prefix("color:").and_then(|c| tg::model::Color::parse(Some(c))) {
                    tg::recolor(s, &key, c);
                }
            }
            None => {}
        }
    });
}

/// Builds a `drag::Event::Move` in the list's zoomed view-point coordinate space
/// (`packages/app/src/shell/titlebar/tab-groups-ui.tsx`: `moveEvent.clientY - listRect.top`).
/// `d.start_y` is element-local (`0..h`), whereas `on_layout_tx` rects and `d.window_point()`
/// share zoomed view points; `drag::step` computes `content_y = y - list_top` and compensates
/// `offset_y` for pre-slop and mid-drag scrolls via `press_top - list_top`.
fn drag_move(s: &App, d: &Drag, now: f64) -> drag::Event {
    let pt = d.window_point();
    let (geometry, list_top) = if tg::state(s).drag.needs_geometry(d.dx, d.dy) {
        let geom = measure_geometry(s);
        let top = geom.as_ref().map(|g| g.list_top);
        (geom, top)
    } else {
        (None, current_list_top(s))
    };
    drag::Event::Move { x: pt[0], y: pt[1], dx: d.dx, dy: d.dy, list_top, geometry, now }
}

fn current_list_top(s: &App) -> Option<f32> {
    s.kernel.slots.untracked(&tg::LAYOUT).rects.borrow().get("list").map(|r| r[1])
}

fn dispatch_drag(
    s: &mut App,
    d: &Drag,
    down_source: impl FnOnce() -> drag::Source,
    selected_on_down: Option<String>,
    tx: &mut Tx,
) {
    if !tg::state(s).filter.text.trim().is_empty() {
        if d.phase == Phase::Down
            && let Some(uid) = selected_on_down
        {
            tg::drag_step(s, drag::Event::SelectedOnDown { uid }, tx);
        } else if d.phase == Phase::Up && d.cancelled() {
            tg::drag_step(s, drag::Event::Cancel, tx);
        }
        return;
    }
    let now = *s.clock;
    let event = match d.phase {
        Phase::Down => drag::Event::Down {
            source: down_source(),
            touch: session_view::style::touch_controls(),
            list_top: current_list_top(s),
            selected_on_down,
        },
        Phase::Move => drag_move(s, d, now),
        Phase::Up if d.cancelled() => drag::Event::Cancel,
        Phase::Up => drag::Event::Up,
    };
    tg::drag_step(s, event, tx);
}

fn header_drag(s: &mut App, key: &str, d: &mut Drag, tx: &mut Tx) {
    dispatch_drag(s, d, || drag::Source::Group { group_key: key.to_owned() }, None, tx);
}

#[allow(clippy::too_many_arguments)]
pub(super) fn tab_drag(s: &mut App, tkey: &str, uid: &str, tab_index: usize, group_key: Option<String>, manual_id: Option<String>, d: &mut Drag, tx: &mut Tx) {
    if d.phase == Phase::Down && super::selection::enabled(s) && super::selection::is_modifier(tx.mods()) {
        return;
    }
    // Mouse-down selects tabs immediately on desktop (`ours.md` §5.8), before any drag starts.
    let selected_on_down = if d.phase == Phase::Down && !session_view::style::touch_controls() && s.current_tab().as_deref() != Some(uid) {
        s.select_tab(uid, tx);
        Some(uid.to_owned())
    } else {
        None
    };
    if tg::handle_tab_tear(s, uid, tab_index, d, tx) {
        return;
    }
    dispatch_drag(s, d, || drag::Source::Tab { tab_key: tkey.to_owned(), group_key, manual_id }, selected_on_down, tx);
}

fn measure_geometry(s: &App) -> Option<drag::Geometry> {
    let items = tg::metas(s);
    let groups = tg::groups(s, &items)?;
    let rects = s.kernel.slots.untracked(&tg::LAYOUT).rects.borrow();
    let list_rect = rects.get("list").copied()?;
    let top = list_rect[1];
    let mut blocks = Vec::new();
    let mut rows = Vec::new();
    let mut probe = String::new();
    let lookup_rect = |probe: &mut String, prefix: &str, id: &str| -> Option<[f32; 4]> {
        let len = prefix.len().saturating_add(id.len());
        if len <= 128 {
            let mut buf = [0u8; 128];
            buf[..prefix.len()].copy_from_slice(prefix.as_bytes());
            buf[prefix.len()..len].copy_from_slice(id.as_bytes());
            if let Ok(key) = std::str::from_utf8(&buf[..len]) {
                return rects.get(key).copied();
            }
        }
        probe.clear();
        probe.reserve(len);
        probe.push_str(prefix);
        probe.push_str(id);
        rects.get(probe.as_str()).copied()
    };
    for g in &groups {
        let grouped = g.kind != Kind::Ungrouped;
        let mid = g.manual_id().map(str::to_owned);
        let section_rect = lookup_rect(&mut probe, "section:", &g.key);
        let tab_rect = |probe: &mut String, pos: usize, tk: &str| -> Option<[f32; 4]> {
            let expected = section_rect.map(|sr| {
                let rows_y = sr[1] + if grouped { HEAD_H + ROW_GAP } else { 0.0 };
                let indent = if grouped { 16.0 } else { 0.0 };
                [sr[0] + indent, rows_y + pos as f32 * PITCH, (sr[2] - indent).max(0.0), ROW_H]
            });
            match (lookup_rect(probe, "tab:", tk), expected) {
                (Some(measured), Some(exp)) if (measured[1] - exp[1]).abs() <= 0.5 => Some(measured),
                (Some(measured), None) => Some(measured),
                (_, exp) => exp,
            }
        };
        if let Some(sr) = section_rect {
            if grouped {
                blocks.push(drag::Block::Group {
                    key: g.key.clone(),
                    manual_id: mid.clone(),
                    tabs: g.all.iter().map(|&i| items[i].key.clone()).collect(),
                    top: sr[1] - top,
                    bottom: sr[1] - top + sr[3],
                });
            } else {
                for (pos, &i) in g.visible.iter().enumerate() {
                    let tk = &items[i].key;
                    if let Some(tr) = tab_rect(&mut probe, pos, tk) {
                        blocks.push(drag::Block::Tab { key: tk.clone(), top: tr[1] - top, bottom: tr[1] - top + tr[3] });
                    }
                }
            }
        }
        if grouped
            && let Some(hr) = lookup_rect(&mut probe, "header:", &g.key)
        {
            rows.push(drag::StripRow::Header {
                group_key: g.key.clone(),
                manual_id: mid.clone(),
                color: g.color,
                collapsed: g.collapsed,
                first_tab: g.all.first().map(|&i| items[i].key.clone()),
                last_tab: g.all.last().map(|&i| items[i].key.clone()),
                top: hr[1] - top,
                bottom: hr[1] - top + hr[3],
            });
        }
        let vis_len = g.visible.len();
        for (pos, &i) in g.visible.iter().enumerate() {
            let tk = &items[i].key;
            if let Some(tr) = tab_rect(&mut probe, pos, tk) {
                rows.push(drag::StripRow::Tab {
                    tab_key: tk.clone(),
                    group_key: grouped.then(|| g.key.clone()),
                    manual_id: mid.clone(),
                    color: grouped.then_some(g.color),
                    is_last: pos + 1 == vis_len,
                    top: tr[1] - top,
                    bottom: tr[1] - top + tr[3],
                });
            }
        }
    }
    let next_color = tg::model::next_manual_color(&tg::state(s).doc.manual_groups);
    Some(drag::Geometry {
        list_left: list_rect[0],
        list_top: top,
        list_width: list_rect[2],
        rtl: opencode_i18n::direction() == opencode_i18n::Direction::Rtl,
        freeform: tg::effective_mode(s) == Mode::None,
        next_color: Some(next_color),
        blocks,
        rows,
    })
}

#[cfg(not(target_arch = "wasm32"))]
fn seed_tab_groups_scene(s: &mut App) {
    crate::scenes::open_scene(s);
    s.finish_stream();
    crate::scenes::side_tabs(s);
    s.settings.sidebar_organize = crate::settings::Organize::List;
    s.settings.tab_groups = Some(true);
}

#[cfg(not(target_arch = "wasm32"))]
rune_register::register!(crate::scenes::SCENE_LIST: crate::scenes::Scene = [
    // Experimental Tab groups: side tabs grouped by project.
    ("sidebar-tab-groups-project", |s| {
        seed_tab_groups_scene(s);
        tg::set_mode(s, Mode::Project);
    }),
    // Experimental Tab groups: side tabs with two colored manual groups + ungrouped tabs.
    ("sidebar-tab-groups-manual", |s| {
        seed_tab_groups_scene(s);
        let keys: Vec<String> = s.tabs.iter().map(tg::tab_key).collect();
        tg::update(s, |d| {
            d.mode = Mode::None;
            d.manual_groups = vec![
                tg::ManualGroup { id: "mg1".into(), name: "Frontend".into(), color: Hue::Blue },
                tg::ManualGroup { id: "mg2".into(), name: "Backend".into(), color: Hue::Green },
            ];
            for (k, gid) in keys.iter().zip(["mg1", "mg1", "mg2", "mg2"]) {
                d.manual_assignments.insert(k.clone(), gid.into());
            }
        });
    }),
]);
