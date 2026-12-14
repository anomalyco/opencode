//! Pane tab strip (`tab_bar`), tab triggers, New tab triggers, close button, and strip width layout.

mod trigger;

use std::rc::Rc;

use opencode_ui::focus::FocusExt;
use opencode_ui::keymap::Bind;
use opencode_ui::palette::Pal;
use opencode_ui::style::{UI, UI_SMALL};
use rune::{
    Anim, Color, Drag, El, Live, PointerPress, TextStyle, Tx, WheelEvent, el, icon, row, text,
};
use rune_theme_opencode::icons as ic;

use crate::SessionPane;
use crate::drag::side_tab_gesture;
use crate::host::PanelsHost;
use crate::state::{
    FocusMode, MouseClose, NewTabEntry, ResolvedEntry, SideMenu, StripScroll, close_side_tab,
    release_pane_width_hold, toggle_bottom_region,
};

use super::pane::pane_slug;
use trigger::{new_tab_trigger, tab_natural, tab_trigger};

const INSTANT: Anim = Anim::INSTANT;
/// A strip's narrowest tab (`tabs.css:503`).
const TAB_MIN_W: f32 = 72.0;
/// Inline-start/end scroll-fade width (`tab-strip-scroll.ts`).
const FADE: f32 = 24.0;

/// A tab's words: Desktop's trigger sets `font-variant-numeric: tabular-nums` (`tabs.css:554`),
/// whose `tnum` in Inter changes letters' advances too (`New tab` 50.797 against 50.891).
pub const TAB_UI: TextStyle = UI.features("\"tnum\"");
const TAB_SMALL: TextStyle = UI_SMALL.features("\"tnum\"");

/// What a closable tab takes after its label: the wrapper's 8 pt gap, the 20 pt close button and
/// the 4 pt end padding (`tabs-trigger-wrapper`, `tabs.css`).
const CLOSE_END: f32 = 8.0 + 20.0 + 4.0;

/// A tab key as an element key.
pub(crate) fn safe_id(key: &str) -> String {
    let mut out = String::with_capacity(key.len());
    let mut last = 0;
    for (i, b) in key.bytes().enumerate() {
        let repl = match b {
            b':' => '-',
            b'/' => '_',
            _ => continue,
        };
        out.push_str(&key[last..i]);
        out.push(repl);
        last = i + 1;
    }
    out.push_str(&key[last..]);
    out
}

pub(super) fn is_pane_focused(
    host: &dyn PanelsHost,
    pane: SessionPane,
    entries: &[&ResolvedEntry],
    pane_active: Option<&str>,
) -> bool {
    // While the keyboard is the chat's, or a menu's (Desktop's side focus is the last focus, click
    // or key inside `#review-panel`; a menu's items sit in a portal outside it), the selected tab
    // rests at the strip's muted ink.
    // A plugin's field in the selected tab (the browser's address) holds the keyboard there too:
    // a press on it is a press inside the region, though it doesn't reach the pane's own press.
    let field_in_tab = entries
        .iter()
        .find(|e| pane_active == Some(e.key.as_str()))
        .is_some_and(|e| host.plugin_field_focused(e.plugin));
    // The composer's focus is the side region's input: reading the composer would rebuild the
    // region on every keystroke in it.
    let composing = host.composer_focused_untracked();
    let side = host.side();
    // A focused input inside `#review-panel` fires `focusin` there, lighting the tab even if the
    // region itself was unfocused (`closed-tabs.ts:146-153,186-193`, `side-region.tsx:108`,
    // `tabs.css:561-582`).
    match side.focus.mode() {
        FocusMode::Quiet => false,
        FocusMode::Active => {
            (side.active_pane_focus == pane || field_in_tab)
                && !composing
                && !host.popup_holds_focus()
        }
        FocusMode::Unfocused => field_in_tab && !composing && !host.popup_holds_focus(),
    }
}

struct TabBarPrep {
    slug: &'static str,
    slot: usize,
    focused: bool,
    leads: Vec<Option<El>>,
    widths: Vec<f32>,
    total_tabs: usize,
    overflowing: bool,
    lead: bool,
    scroll_key: String,
    at: Rc<[StripScroll; 3]>,
    menu_open: bool,
    toggle_in_strip: bool,
}

#[allow(clippy::too_many_arguments)]
#[inline(never)]
fn prepare_tab_bar(
    host: &dyn PanelsHost,
    p: &Pal,
    pane: SessionPane,
    session_id: &str,
    pane_w: f32,
    entries: &[&ResolvedEntry],
    pane_active: Option<&str>,
    shown_new_id: Option<&str>,
    live_new_len: usize,
    reserve_toggle: bool,
) -> TabBarPrep {
    // Desktop's panel strip (`tabs.css`, `#review-panel` / `#bottom-panel`): 28 tall tabs 8 apart
    // from a 12 inset, the "+" after the last. The tabs share the room evenly, none wider than
    // its content nor narrower than 72 (`tabs.css:501`); past that the strip scrolls, the "+"
    // staying at its end, and each edge feathers by as much as is scrolled past it, up to 24
    // (`tab-strip-scroll.ts`).
    let slug = pane_slug(pane);
    let controls = pane == SessionPane::Bottom || reserve_toggle;
    let room = pane_w - 24.0 - if controls { 36.0 } else { 0.0 } - 36.0;
    let new_natural = 10.0
        + rune::text::measure(opencode_i18n::t!("session.tab.new"), &[], TAB_UI, None).0
        + CLOSE_END;
    let focused = is_pane_focused(host, pane, entries, pane_active);
    let active_of =
        |e: &ResolvedEntry| shown_new_id.is_none() && pane_active == Some(e.key.as_str());
    // A panel's own label (`PanelTab.label`) takes the icon's and the title's place, dimmed when the pane is unfocused (`tabs.css:561-582`).
    let leads: Vec<Option<El>> = entries
        .iter()
        .map(|e| e.provider.lead(host, p, &e.tab, active_of(e) && focused))
        .collect();
    let naturals: Vec<f32> = entries
        .iter()
        .zip(&leads)
        .map(|(e, l)| tab_natural(e, l.is_some()) + host.panel_tab_extra_w(e.plugin, &e.tab))
        .chain(std::iter::repeat_n(new_natural, live_new_len))
        .collect();
    let total_tabs = naturals.len();
    let slot = pane as usize;
    let hold = host.side().width_holds[slot].active(session_id, pane_w, total_tabs);
    let gaps = 8.0 * total_tabs.saturating_sub(1) as f32;
    let widths = strip_widths(&naturals, (room - hold).max(0.0) - gaps);
    let total_drawn_w: f32 = widths.iter().sum::<f32>() + gaps;
    let overflowing = total_drawn_w > room + 0.5;
    let lead = entries
        .iter()
        .find(|e| !e.tab.pinned)
        .is_some_and(|e| e.tab.first);
    let scroll_key = format!("side-tab-scroll-{slug}");
    let at = host.side().strips.clone();
    let menu_open = matches!(host.side().menu, SideMenu::Add { pane: mp, .. } if mp == pane);
    let toggle_in_strip =
        reserve_toggle && pane != SessionPane::Bottom && super::toggle_in_strip(host);
    TabBarPrep {
        slug,
        slot,
        focused,
        leads,
        widths,
        total_tabs,
        overflowing,
        lead,
        scroll_key,
        at,
        menu_open,
        toggle_in_strip,
    }
}

#[inline(never)]
fn tab_list_base(slug: &'static str) -> El {
    row()
        .key(format!("side-tab-list-{slug}"))
        .gap(8.0)
        .center_y()
}

#[inline(never)]
fn tab_viewport_base(
    at: Rc<[StripScroll; 3]>,
    slot: usize,
    scroll_key: String,
    overflowing: bool,
) -> (El, [Live<f32>; 2]) {
    let [start_fade, end_fade] = strip_fades((Rc::as_ptr(&at).addr(), slot));
    if !overflowing {
        start_fade.set(0.0);
        end_fade.set(0.0);
    }
    let (start_cb, end_cb) = (start_fade.clone(), end_fade.clone());
    let viewport = row()
        .key(scroll_key)
        .h(28.0)
        .shrink()
        .min_w(0.0)
        .scroll_x()
        .scroll_margin(FADE)
        .on_scroll_offset(move |pos| {
            at[slot].x.set(pos.offset[0]);
            let start_dist = if pos.max[0] > 0.0 { pos.offset[0] } else { 0.0 };
            let end_dist = if pos.max[0] > 0.0 {
                pos.max[0] - pos.offset[0]
            } else {
                0.0
            };
            start_cb.set(fade_width_frac(start_dist));
            end_cb.set(fade_width_frac(end_dist));
        });
    (viewport, [start_fade, end_fade])
}

#[inline(never)]
fn tab_strip_base(slug: &'static str) -> El {
    // The `+` right after the tabs, and at the strip's end once they scroll (`side-region.tsx`,
    // the list's sticky last child).
    row()
        .key(format!("side-tabs-{slug}"))
        .gap(8.0)
        .center_y()
        .grow(1.0)
        .min_w(0.0)
}

#[inline(never)]
fn add_tab_button_face(p: &Pal, slug: &'static str, menu_open: bool) -> El {
    let mut add = strip_icon_btn(
        p,
        format!("side-add-{slug}"),
        opencode_i18n::t!("session.tab.add"),
        28.0,
        6.0,
    )
    .expanded(menu_open)
    .focus_inset(p)
    .fill(if menu_open {
        p.pressed
    } else {
        Color::TRANSPARENT
    })
    .child(icon(&ic::PLUS, 16.0).color(if menu_open { p.icon } else { p.icon_muted }));
    // Suppress the tooltip while the menu is open so it doesn't cover the first item.
    if !menu_open {
        add = add.help(opencode_i18n::t!("session.tab.add"));
    }
    add
}

#[inline(never)]
fn bottom_hide_button_face(p: &Pal) -> El {
    strip_icon_btn(
        p,
        "bottom-hide",
        opencode_i18n::t!("session.panel.bottom.hide"),
        28.0,
        6.0,
    )
    .help(opencode_i18n::t!("session.panel.bottom.hide"))
    .help_keys(Bind::BottomToggle.keycaps())
    .child(icon(&ic::CHEVRON_DOWN, 16.0).color(p.icon_muted))
}

#[inline(never)]
fn side_toggle_slot_face(in_strip: bool) -> El {
    // Reserves space at the end of the top tab bar for the persistent floating `side-toggle` button (`size-7`).
    // While open, this slot owns the button's Tab stop right after `+` (`opencode#65213`, `UP-131`)
    // while `side-toggle` paints unclipped above it and draws its `focus_ring_for` keyboard ring.
    let slot = el().key("side-toggle-slot").size(28.0, 28.0);
    if in_strip {
        slot.role("button")
            .label_static(opencode_i18n::t!("command.review.toggle"))
            .expanded(true)
            .help(opencode_i18n::t!("command.review.toggle"))
            .help_keys(opencode_ui::keymap::Bind::SideToggle.keycaps())
            .radius(6.0)
            .no_focus_ring()
    } else {
        slot
    }
}

#[allow(clippy::too_many_arguments)]
#[inline(never)]
fn assemble_tab_bar(
    p: &Pal,
    slug: &'static str,
    viewport: El,
    [start_fade, end_fade]: [Live<f32>; 2],
    strip: El,
    add_btn: El,
    compact: bool,
    trailing: Option<El>,
) -> El {
    // Stationary edge-pinned gradient scrims over `p.bg_base` replace `ScrollFade::feather` so
    // the horizontal tab strip stays in the main render pass with zero offscreen `Kind::Layer`.
    // Rune mirrors `linear_gradient` automatically in RTL (`el/direction.rs:mirror_visual`), while
    // `origin.x` is physical so `live_w_frac` scales inward from each edge in both LTR and RTL.
    let rtl = opencode_i18n::direction() == opencode_i18n::Direction::Rtl;
    let (start_ox, end_ox) = if rtl { (1.0, 0.0) } else { (0.0, 1.0) };
    let clear = p.bg_base.alpha(0.0);
    let start_scrim = el()
        .key(format!("side-tab-fade-start-{slug}"))
        .pin(Some(0.0), Some(0.0), None, Some(0.0))
        .w(FADE)
        .origin(start_ox, 0.5)
        .linear_gradient(
            std::f32::consts::FRAC_PI_2,
            [(0.0, p.bg_base), (1.0, clear)],
        )
        .live_w_frac(&start_fade)
        .inert()
        .a11y_hidden();
    let end_scrim = el()
        .key(format!("side-tab-fade-end-{slug}"))
        .pin(None, Some(0.0), Some(0.0), Some(0.0))
        .w(FADE)
        .origin(end_ox, 0.5)
        .linear_gradient(
            -std::f32::consts::FRAC_PI_2,
            [(0.0, p.bg_base), (1.0, clear)],
        )
        .live_w_frac(&end_fade)
        .inert()
        .a11y_hidden();
    let viewport_frame = row()
        .key(format!("side-tab-frame-{slug}"))
        .h(28.0)
        .shrink()
        .min_w(0.0)
        .child(viewport)
        .child(start_scrim)
        .child(end_scrim);
    let strip = strip.child(viewport_frame).child(add_btn);
    // Every pane's strip is `--tabs-bar-height` tall (or compact 28 pt for Bottom tape).
    let bar_h = if compact {
        crate::width::COMPACT_BOTTOM_BAR_H
    } else {
        48.0
    };
    let pad_x = if compact { 8.0 } else { 12.0 };
    row()
        .w_full()
        .h(bar_h)
        .pl(pad_x)
        .pr(pad_x)
        .gap(if compact { 4.0 } else { 8.0 })
        .center_y()
        .window_drag()
        .child(strip)
        .children(trailing)
}

#[allow(clippy::too_many_arguments)]
pub(super) fn tab_bar<H: PanelsHost + 'static>(
    host: &H,
    p: &Pal,
    pane: SessionPane,
    (session_id, pane_w): (&str, f32),
    entries: &[&ResolvedEntry],
    pane_active: Option<&str>,
    _preview_key: Option<&str>,
    shown_new_id: Option<&str>,
    live_new: &[&NewTabEntry],
    reserve_toggle: bool,
    compact: bool,
) -> El {
    let prep = prepare_tab_bar(
        host,
        p,
        pane,
        session_id,
        pane_w,
        entries,
        pane_active,
        shown_new_id,
        live_new.len(),
        reserve_toggle,
    );
    let slot = prep.slot;
    let lead = prep.lead;
    let (wheel_at, laid_at) = (prep.at.clone(), prep.at.clone());
    let (wheel_key, laid_key) = (prep.scroll_key.clone(), prep.scroll_key.clone());
    let sid = session_id.to_owned();
    let mut list = tab_list_base(prep.slug)
        // A strip that grows glides to its end, to show the new tab, or to its start when the
        // tab opened at its lead (`nextTabStripScrollLeft`); the first layout of a session's
        // strip only notes where it stands.
        .on_layout_tx(move |_: &mut H, [_, _, w, _]: [f32; 4], tx: &mut Tx| {
            on_strip_layout(&laid_at, slot, &sid, lead, &laid_key, w, tx);
        });

    let total_tabs = prep.total_tabs;
    let overflowing = prep.overflowing;
    let make_close = |closed_w: f32, idx: usize| MouseClose {
        session_id: session_id.to_owned(),
        pane_w,
        closed_w,
        is_last: idx + 1 == total_tabs,
        overflowing,
        remaining: total_tabs.saturating_sub(1),
        gap: 8.0,
    };
    let mut widths = prep.widths.into_iter();
    let mut tab_idx = 0usize;
    for (entry, lead_el) in entries.iter().zip(prep.leads) {
        let dragging = host.side().pane_drag.dragging() == Some(entry.key.as_str());
        let width = widths.next().unwrap_or(TAB_MIN_W);
        let active = shown_new_id.is_none() && pane_active == Some(entry.key.as_str());
        list = list.child(tab_trigger::<H>(
            p,
            pane,
            entry,
            lead_el,
            width,
            active,
            prep.focused,
            dragging,
            make_close(width, tab_idx),
        ));
        tab_idx += 1;
    }
    for nt in live_new {
        let width = widths.next().unwrap_or(TAB_MIN_W);
        let active = shown_new_id == Some(nt.id.as_str());
        list = list.child(new_tab_trigger::<H>(
            p,
            pane,
            &nt.id,
            width,
            active,
            prep.focused,
            make_close(width, tab_idx),
        ));
        tab_idx += 1;
    }

    let (viewport, fades) = tab_viewport_base(prep.at, slot, prep.scroll_key, overflowing);
    // A notch of an upright wheel moves the strip 50 sideways, down to the right
    // (`tab-strip-scroll.ts`); a sideways one scrolls it as any horizontal viewport.
    let viewport = viewport
        .on_wheel(move |_: &mut H, e: WheelEvent, tx: &mut Tx| {
            on_strip_wheel(&wheel_at, slot, &wheel_key, e, tx)
        })
        .child(list);

    // Leaving the strip releases any mouse-close tab width hold (`tab-strip-widths.ts:74`).
    let strip =
        tab_strip_base(prep.slug).on_hover_change(move |s: &mut H, inside: bool, tx: &mut Tx| {
            if !inside && release_pane_width_hold(s, pane) {
                tx.instant();
            } else {
                tx.live_only();
            }
        });
    let add_btn = add_tab_button_face(p, prep.slug, prep.menu_open)
        .on_press(move |s: &mut H, tx: &mut Tx| on_toggle_add_menu(s, pane, tx))
        .on_secondary_press(move |s: &mut H, _: PointerPress, tx: &mut Tx| {
            on_open_add_menu(s, pane, tx)
        });

    let trailing = if pane == SessionPane::Bottom {
        Some(
            bottom_hide_button_face(p)
                .on_press(|s: &mut H, tx: &mut Tx| toggle_bottom_region(s, tx)),
        )
    } else if reserve_toggle {
        let slot = side_toggle_slot_face(prep.toggle_in_strip);
        Some(if prep.toggle_in_strip {
            slot.on_press(|s: &mut H, tx: &mut Tx| crate::state::press_side_toggle(s, tx))
        } else {
            slot
        })
    } else {
        None
    };

    assemble_tab_bar(
        p, prep.slug, viewport, fades, strip, add_btn, compact, trailing,
    )
}

#[inline(never)]
fn compact_grip_face(p: &Pal, entry: &ResolvedEntry, focused: bool) -> El {
    let mut grip = el()
        .key(format!("side-compact-tab-{}", safe_id(&entry.key)))
        .role("tab")
        .label(entry.tab.title.clone())
        .help(entry.tab.file.as_ref().unwrap_or(&entry.tab.title).clone())
        .size(22.0, 22.0)
        .radius(5.0)
        .center()
        .hover(p.hover)
        .press(p.pressed)
        .hover_motion(INSTANT, INSTANT);
    if let Some(glyph) = &entry.tab.icon {
        grip = grip.child(icon(glyph, 13.0).color(if focused { p.text } else { p.muted }));
    } else {
        grip = grip.child(text("•").font(TAB_SMALL).color(p.muted));
    }
    grip
}

#[inline(never)]
fn compact_close_face(p: &Pal, key: &str) -> El {
    strip_icon_btn(
        p,
        format!("side-compact-close-{}", safe_id(key)),
        opencode_i18n::t!("common.close"),
        20.0,
        4.0,
    )
    .help(opencode_i18n::t!("common.close"))
    .child(icon(&ic::CLOSE, 12.0).color(p.icon_muted))
}

#[inline(never)]
fn compact_bar_frame(grip: Option<El>, close: Option<El>) -> El {
    row()
        .w_full()
        .h(crate::width::COMPACT_SIDE_BAR_H)
        .px(4.0)
        .gap(2.0)
        .center()
        .window_drag()
        .children(grip)
        .children(close)
}

/// Sleek narrow header bar for a compact vertical Side tape (`<= 88 pt` wide): keeps the
/// active tab draggable between panes plus a direct close button without overflowing.
pub(super) fn compact_side_bar<H: PanelsHost + 'static>(
    host: &H,
    p: &Pal,
    pane: SessionPane,
    entries: &[&ResolvedEntry],
    pane_active: Option<&str>,
) -> El {
    let active = pane_active
        .and_then(|k| entries.iter().find(|e| e.key == k).copied())
        .or_else(|| entries.first().copied());
    let Some(entry) = active else {
        return compact_bar_frame(None, None);
    };
    let (drag_key, drag_title, close_key, menu_key) = (
        entry.key.clone(),
        entry.tab.title.clone(),
        entry.key.clone(),
        entry.key.clone(),
    );
    let draggable = !entry.tab.pinned && entry.tab.draggable;
    let focused = is_pane_focused(host, pane, entries, pane_active);
    let grip = compact_grip_face(p, entry, focused)
        .on_secondary_press(move |s: &mut H, ev: PointerPress, tx: &mut Tx| {
            on_open_tab_menu(s, &menu_key, ev, tx)
        })
        .on_drag(move |s: &mut H, d: &mut Drag, tx: &mut Tx| {
            side_tab_gesture(s, &drag_key, &drag_title, draggable, focused, d, tx);
        });
    let close = entry.tab.can_close().then(|| {
        compact_close_face(p, &entry.key)
            .on_press(move |s: &mut H, tx: &mut Tx| close_side_tab(s, &close_key, tx))
    });
    compact_bar_frame(Some(grip), close)
}

fn strip_icon_btn(
    p: &Pal,
    key: impl Into<String>,
    label: &'static str,
    size: f32,
    radius: f32,
) -> El {
    let key: String = key.into();
    el().key(key)
        .role("button")
        .label_static(label)
        .size(size, size)
        .radius(radius)
        .center()
        .hover(p.hover)
        .press(p.pressed)
        .hover_motion(INSTANT, INSTANT)
}

/// How wide a strip's tabs are, given each one's content width and the room they share (the
/// strip's, less its gaps): Desktop's `flex: 1 1 0; min-width: 72px; max-width: max-content`
/// (`tabs.css:501`). The room is shared evenly; a tab whose content needs less than its share
/// keeps to its content and leaves the rest to the others; none is narrower than 72, so past 72
/// each the strip is wider than its room and scrolls.
fn strip_widths(naturals: &[f32], room: f32) -> Vec<f32> {
    let mut order: Vec<usize> = (0..naturals.len()).collect();
    order.sort_by(|&a, &b| naturals[a].total_cmp(&naturals[b]));
    let mut out = vec![TAB_MIN_W; naturals.len()];
    let (mut left, mut rest) = (room, naturals.len());
    for i in order {
        let w = naturals[i].min(left / rest as f32).max(TAB_MIN_W);
        out[i] = w;
        left -= w;
        rest -= 1;
    }
    out
}

fn on_strip_layout(
    laid_at: &Rc<[StripScroll; 3]>,
    slot: usize,
    sid: &str,
    lead: bool,
    laid_key: &str,
    w: f32,
    tx: &mut Tx,
) {
    let laid = laid_at[slot].laid.replace(Some((sid.to_owned(), w, lead)));
    let Some((_, was_w, was_lead)) = laid.filter(|l| l.0 == sid) else {
        return;
    };
    if w <= was_w {
        return;
    }
    tx.scroll_to(
        laid_key.to_owned(),
        if !was_lead && lead { 0.0 } else { w },
        0.0,
    );
}

fn on_strip_wheel(
    wheel_at: &Rc<[StripScroll; 3]>,
    slot: usize,
    wheel_key: &str,
    e: WheelEvent,
    tx: &mut Tx,
) -> bool {
    // Off macOS Shift turns a wheel sideways, but Chromium hands the page its upright delta.
    let shifted = !cfg!(target_os = "macos") && e.mods.shift && e.dy == 0.0;
    let (dx, dy) = if shifted { (0.0, e.dx) } else { (e.dx, e.dy) };
    if dy.abs() <= dx.abs() {
        return false;
    }
    tx.scroll_to_x(
        wheel_key.to_owned(),
        wheel_at[slot].x.get() + if dy < 0.0 { 50.0 } else { -50.0 },
    );
    true
}

fn open_add_menu_with(
    host: &mut dyn PanelsHost,
    pane: SessionPane,
    active: Option<usize>,
    tx: &mut Tx,
) {
    host.wake_panel_launchers();
    let side = host.side_mut();
    side.focus.press();
    side.active_pane_focus = pane;
    side.menu = SideMenu::Add { pane, active };
    host.set_composer_focused(false);
    tx.focus_when_shown("side-add-menu", false);
}

fn on_toggle_add_menu(host: &mut dyn PanelsHost, pane: SessionPane, tx: &mut Tx) {
    tx.instant();
    release_pane_width_hold(host, pane);
    if matches!(host.side().menu, SideMenu::Add { pane: mp, .. } if mp == pane) {
        host.side_mut().menu = SideMenu::Closed;
        return;
    }
    open_add_menu_with(host, pane, tx.focus_visible().then_some(0), tx);
}

fn on_open_add_menu(host: &mut dyn PanelsHost, pane: SessionPane, tx: &mut Tx) {
    tx.instant();
    release_pane_width_hold(host, pane);
    open_add_menu_with(host, pane, None, tx);
}

fn on_open_tab_menu(host: &mut dyn PanelsHost, key: &str, ev: PointerPress, tx: &mut Tx) {
    tx.instant();
    host.side_mut().menu = SideMenu::Tab {
        key: key.to_owned(),
        x: ev.x,
        y: ev.y,
    };
}

/// Width fraction (`0.0..=1.0`) matching `ScrollFade::feather`'s partial-scroll width ramp;
/// omits the scrim completely when `dist <= 0.5 pt`.
#[inline]
fn fade_width_frac(dist: f32) -> f32 {
    if dist <= 0.5 {
        0.0
    } else {
        (dist / FADE).clamp(0.0, 1.0)
    }
}

/// Bounded per-(window, pane) `Live<f32>` pair driving inline-start/end scrim width fraction.
fn strip_fades(key: (usize, usize)) -> [Live<f32>; 2] {
    const CAP: usize = 32;
    thread_local! {
        static FADES: std::cell::RefCell<Vec<((usize, usize), [Live<f32>; 2])>> = const { std::cell::RefCell::new(Vec::new()) };
    }
    FADES.with_borrow_mut(|entries| {
        if let Some((_, pair)) = entries.iter().find(|(k, _)| *k == key) {
            return pair.clone();
        }
        if entries.len() >= CAP {
            entries.remove(0);
        }
        let pair = [Live::new(0.0), Live::new(0.0)];
        entries.push((key, pair.clone()));
        pair
    })
}
