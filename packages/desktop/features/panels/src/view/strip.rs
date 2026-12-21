//! Pane tab strip (`tab_bar`), tab triggers, New tab triggers, close button, and strip width layout.

mod trigger;
mod widths;

use std::collections::VecDeque;
use std::rc::Rc;

use opencode_ui::focus::FocusExt;
use opencode_ui::keymap::Bind;
use opencode_ui::palette::Pal;
use opencode_ui::virtual_key::with_prefixed_key;
use rune::{Color, Drag, El, Live, PointerPress, Tx, WheelEvent, el, icon, row, text};
use rune_theme_opencode::icons as ic;

use crate::SessionPane;
use crate::drag::side_tab_gesture;
use crate::host::PanelsHost;
use crate::state::{
    FocusMode, NewTabEntry, ResolvedEntry, SideMenu, StripScroll, close_side_tab,
    release_pane_width_hold, toggle_bottom_region,
};

use trigger::{CloseSpec, new_tab_trigger, tab_trigger};
pub use widths::TAB_UI;
use widths::{TAB_MIN_W, TAB_SMALL, new_tab_natural, pane_widths, separate_groups, tab_natural};

/// Inline-start/end scroll-fade width (`tab-strip-scroll.ts`).
const FADE: f32 = 24.0;

struct PaneKeys {
    scroll: &'static str,
    frozen: &'static str,
    tab_list: &'static str,
    tabs: &'static str,
    add: &'static str,
    fade_start: &'static str,
    fade_end: &'static str,
    frame: &'static str,
    panel: &'static str,
    compact_tab_list: &'static str,
}

macro_rules! make_pane_keys {
    ($slug:literal) => {
        PaneKeys {
            frozen: concat!("side-tab-frozen-", $slug),
            scroll: concat!("side-tab-scroll-", $slug),
            tab_list: concat!("side-tab-list-", $slug),
            tabs: concat!("side-tabs-", $slug),
            add: concat!("side-add-", $slug),
            fade_start: concat!("side-tab-fade-start-", $slug),
            fade_end: concat!("side-tab-fade-end-", $slug),
            frame: concat!("side-tab-frame-", $slug),
            panel: concat!("pane-panel-", $slug),
            compact_tab_list: concat!("side-compact-tab-list-", $slug),
        }
    };
}

const SIDE_KEYS: PaneKeys = make_pane_keys!("side");
const SPLIT_KEYS: PaneKeys = make_pane_keys!("split");
const BOTTOM_KEYS: PaneKeys = make_pane_keys!("bottom");

const fn pane_keys(pane: SessionPane) -> &'static PaneKeys {
    match pane {
        SessionPane::Side => &SIDE_KEYS,
        SessionPane::Split => &SPLIT_KEYS,
        SessionPane::Bottom => &BOTTOM_KEYS,
    }
}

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
    let side = host.side_untracked();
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
    keys: &'static PaneKeys,
    slot: usize,
    focused: bool,
    leads: Vec<Option<El>>,
    widths: Vec<f32>,
    total_tabs: usize,
    frozen: usize,
    frozen_w: f32,
    overflowing: bool,
    lead: bool,
    scroll_key: &'static str,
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
    in_strip: bool,
    focused: bool,
) -> TabBarPrep {
    // Desktop's panel strip (`tabs.css`, `#review-panel` / `#bottom-panel`): 28 tall tabs 8 apart
    // from a 12 inset, the "+" after the last. The tabs share the room evenly, none wider than
    // its content. When titles run out of room, the strip scrolls, the "+"
    // staying at its end, and each edge feathers by as much as is scrolled past it, up to 24
    // (`tab-strip-scroll.ts`).
    let keys = pane_keys(pane);
    let controls = pane == SessionPane::Bottom || reserve_toggle;
    let room = pane_w - 24.0 - if controls { 36.0 } else { 0.0 } - 36.0;
    let new_natural = new_tab_natural();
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
    let frozen = entries.iter().take_while(|e| e.frozen).count();
    let frozen = if frozen == total_tabs || separate_groups(room) { frozen } else { 0 };
    let available = if frozen == 0 || separate_groups(room - hold) { room - hold } else { room };
    let (widths, frozen_w, overflowing) = pane_widths(&naturals, frozen, available);
    let lead = entries
        .iter()
        .find(|e| !e.frozen && !e.tab.pinned)
        .is_some_and(|e| e.tab.first);
    let scroll_key = keys.scroll;
    let at = host.side().strips.clone();
    let menu_open = matches!(host.side().menu, SideMenu::Add { pane: mp, .. } if mp == pane);
    let toggle_in_strip = reserve_toggle && pane != SessionPane::Bottom && in_strip;
    TabBarPrep {
        keys,
        slot,
        focused,
        leads,
        widths,
        total_tabs,
        frozen,
        frozen_w,
        overflowing,
        lead,
        scroll_key,
        at,
        menu_open,
        toggle_in_strip,
    }
}

#[inline(never)]
fn tab_list_base(keys: &'static PaneKeys) -> El {
    row().key(keys.tab_list).role("tablist").gap(8.0).center_y()
}

#[inline(never)]
fn tab_viewport_base(
    at: Rc<[StripScroll; 3]>,
    slot: usize,
    scroll_key: &'static str,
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
fn tab_strip_base(keys: &'static PaneKeys) -> El {
    // The `+` right after the tabs, and at the strip's end once they scroll (`side-region.tsx`,
    // the list's sticky last child).
    row()
        .key(keys.tabs)
        .gap(8.0)
        .center_y()
        .grow(1.0)
        .min_w(0.0)
}

#[inline(never)]
fn add_tab_button_face(p: &Pal, keys: &'static PaneKeys, menu_open: bool) -> El {
    let mut add = strip_icon_btn(p, keys.add, opencode_i18n::t!("session.tab.add"), 28.0, 6.0)
        .has_popup(rune::HasPopup::Menu)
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
    keys: &'static PaneKeys,
    viewport: Option<El>,
    scroll_content: Option<f32>,
    [start_fade, end_fade]: [Live<f32>; 2],
    strip: El,
    add_btn: El,
    compact: bool,
    end_slots: Vec<El>,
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
        .key(keys.fade_start)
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
        .key(keys.fade_end)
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
    let viewport_frame = viewport.map(|viewport| {
        let frame = row().key(keys.frame).h(28.0);
        // Tab widths are cached during resize. Let flex resize both viewports
        // on every frame, reserving room for one regular tab.
        let frame = match scroll_content {
            Some(w) => frame.grow(1.0).min_w(TAB_MIN_W.min(w)).max_w(w),
            None => frame.shrink().min_w(0.0),
        };
        frame.child(viewport)
            .child(start_scrim)
            .child(end_scrim)
    });
    let strip = strip.children(viewport_frame).child(add_btn);
    // Every pane's strip is `--tabs-bar-height` tall (or compact 28 pt for Bottom tape).
    let bar_h = if compact {
        crate::width::COMPACT_BOTTOM_BAR_H
    } else {
        48.0
    };
    let pad_x = if compact { 8.0 } else { 12.0 };
    let gap = if compact { 4.0 } else { 8.0 };
    let controls = (!end_slots.is_empty() || trailing.is_some()).then(|| {
        row()
            .gap(gap)
            .center_y()
            .no_window_drag()
            .children(end_slots)
            .children(trailing)
    });
    row()
        .w_full()
        .h(bar_h)
        .pl(pad_x)
        .pr(pad_x)
        .gap(gap)
        .center_y()
        .child(strip)
        .children(controls)
}

struct TabBarInput<'a> {
    pane: SessionPane, session_id: &'a str, pane_w: f32,
    entries: &'a [&'a ResolvedEntry], pane_active: Option<&'a str>, shown_new_id: Option<&'a str>,
    live_new: &'a [&'a NewTabEntry], reserve_toggle: bool, compact: bool, in_strip: bool, focused: bool,
}

struct TabItem<'a> {
    pane: SessionPane, sid: &'a Rc<str>, width: f32, active: bool, focused: bool, close: CloseSpec,
}

trait TabBarOps {
    fn wire_list(&self, list: El, at: Rc<[StripScroll; 3]>, slot: usize, sid: Rc<str>, lead: bool, scroll_key: &'static str) -> El;
    fn tab(&self, p: &Pal, item: TabItem<'_>, entry: &ResolvedEntry, lead: Option<El>, dragging: bool) -> El;
    fn new_tab(&self, p: &Pal, item: TabItem<'_>, nid: &str) -> El;
    fn wire_viewport(&self, vp: El, at: Rc<[StripScroll; 3]>, slot: usize, scroll_key: &'static str, frozen: bool) -> El;
    fn wire_strip(&self, strip: El, pane: SessionPane) -> El;
    fn wire_add(&self, btn: El, pane: SessionPane) -> El;
    fn wire_trailing(&self, btn: El, bottom: bool) -> El;
}

impl<H: PanelsHost + 'static> TabBarOps for H {
    fn wire_list(&self, list: El, at: Rc<[StripScroll; 3]>, slot: usize, sid: Rc<str>, lead: bool, scroll_key: &'static str) -> El {
        list.on_layout_tx(move |_: &mut H, [_, _, w, _]: [f32; 4], tx: &mut Tx| on_strip_layout(&at, slot, &sid, lead, scroll_key, w, tx))
    }
    fn tab(&self, p: &Pal, item: TabItem<'_>, entry: &ResolvedEntry, lead: Option<El>, dragging: bool) -> El {
        tab_trigger::<H>(p, item.pane, item.sid, entry, lead, item.width, item.active, item.focused, dragging, item.close)
    }
    fn new_tab(&self, p: &Pal, item: TabItem<'_>, nid: &str) -> El {
        new_tab_trigger::<H>(p, item.pane, item.sid, nid, item.width, item.active, item.focused, item.close)
    }
    fn wire_viewport(&self, vp: El, at: Rc<[StripScroll; 3]>, slot: usize, scroll_key: &'static str, frozen: bool) -> El {
        vp.on_wheel(move |_: &mut H, e: WheelEvent, tx: &mut Tx| {
            let offset = if frozen { at[slot].frozen_x.get() } else { at[slot].x.get() };
            on_strip_wheel(offset, scroll_key, e, tx)
        })
    }
    fn wire_strip(&self, strip: El, pane: SessionPane) -> El {
        strip.on_hover_change(move |s: &mut H, inside: bool, tx: &mut Tx| on_strip_hover(s, pane, inside, tx))
    }
    fn wire_add(&self, btn: El, pane: SessionPane) -> El {
        btn.on_press(move |s: &mut H, tx: &mut Tx| on_toggle_add_menu(s, pane, tx))
            .on_secondary_press(move |s: &mut H, _: PointerPress, tx: &mut Tx| on_open_add_menu(s, pane, tx))
    }
    fn wire_trailing(&self, btn: El, bottom: bool) -> El {
        if bottom { btn.on_press(|s: &mut H, tx: &mut Tx| toggle_bottom_region(s, tx)) }
        else { btn.on_press(|s: &mut H, tx: &mut Tx| crate::state::press_side_toggle(s, tx)) }
    }
}

fn on_strip_hover(s: &mut dyn PanelsHost, pane: SessionPane, inside: bool, tx: &mut Tx) {
    if !inside && release_pane_width_hold(s, pane) { tx.instant(); } else { tx.live_only(); }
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
    in_strip: bool,
    focused: bool,
) -> El {
    let args = TabBarInput { pane, session_id, pane_w, entries, pane_active, shown_new_id, live_new, reserve_toggle, compact, in_strip, focused };
    tab_bar_inner(host, host, p, args)
}

#[inline(never)]
fn tab_bar_inner(host: &dyn PanelsHost, ops: &dyn TabBarOps, p: &Pal, args: TabBarInput<'_>) -> El {
    let TabBarInput { pane, session_id, pane_w, entries, pane_active, shown_new_id, live_new, reserve_toggle, compact, in_strip, focused } = args;
    let prep = prepare_tab_bar(host, p, pane, session_id, pane_w, entries, pane_active, shown_new_id, live_new.len(), reserve_toggle, in_strip, focused);
    let (slot, lead, scroll_key, total_tabs, overflowing) = (prep.slot, prep.lead, prep.scroll_key, prep.total_tabs, prep.overflowing);
    let (wheel_at, laid_at) = (prep.at.clone(), prep.at.clone());
    let sid: Rc<str> = Rc::from(session_id);
    // A strip that grows glides to its end, to show the new tab, or to its start when the
    // tab opened at its lead (`nextTabStripScrollLeft`); the first layout of a session's
    // strip only notes where it stands.
    let mut list = ops.wire_list(tab_list_base(prep.keys), laid_at, slot, sid.clone(), lead, scroll_key);
    let make_close = |closed_w: f32, idx: usize| CloseSpec { pane_w, closed_w, is_last: idx + 1 == total_tabs, overflowing, remaining: total_tabs.saturating_sub(1) };
    let mut frozen = (prep.frozen > 0).then(|| row().role("tablist").gap(8.0).center_y());
    let scroll_content = (prep.frozen > 0 && prep.frozen < total_tabs).then(|| {
        let rest = &prep.widths[prep.frozen..];
        rest.iter().sum::<f32>() + 8.0 * (rest.len() - 1) as f32
    });
    let mut widths = prep.widths.into_iter();
    let mut tab_idx = 0usize;
    for (entry, lead_el) in entries.iter().zip(prep.leads) {
        let dragging = host.side().pane_drag.dragging() == Some(entry.key.as_str());
        let width = widths.next().unwrap_or(TAB_MIN_W);
        let active = shown_new_id.is_none() && pane_active == Some(entry.key.as_str());
        let tab = ops.tab(p, TabItem { pane, sid: &sid, width, active, focused: prep.focused, close: make_close(width, tab_idx) }, entry, lead_el, dragging);
        let tab = if entry.plugin == "browser"
            && let Ok(id) = entry.tab.id.parse()
            && let Some(url) = host.browser_tab_external_url(id)
        {
            let address = url.split(['?', '#']).next().unwrap_or_default();
            if address != entry.tab.title { tab.help_row(address) } else { tab }
        } else {
            tab
        };
        if tab_idx < prep.frozen {
            frozen = frozen.map(|group| group.child(tab));
        } else {
            list = list.child(tab);
        }
        tab_idx += 1;
    }
    for nt in live_new {
        let width = widths.next().unwrap_or(TAB_MIN_W);
        let active = shown_new_id == Some(nt.id.as_str());
        list = list.child(ops.new_tab(p, TabItem { pane, sid: &sid, width, active, focused: prep.focused, close: make_close(width, tab_idx) }, &nt.id));
        tab_idx += 1;
    }

    let has_rest = prep.frozen < total_tabs || total_tabs == 0;
    let frozen = frozen.map(|group| {
        let at = prep.at.clone();
        let key = prep.keys.frozen;
        let viewport = row().key(key)
            .h(28.0)
            .grow(1.0)
            .min_w(0.0)
            .max_w(prep.frozen_w)
            .scroll_x()
            .on_scroll_offset(move |pos| at[slot].frozen_x.set(pos.offset[0]));
        ops.wire_viewport(viewport, prep.at.clone(), slot, key, true).child(group)
    });
    let (viewport, fades) = tab_viewport_base(prep.at, slot, scroll_key, overflowing);
    // A notch of an upright wheel moves the strip 50 sideways, down to the right
    // (`tab-strip-scroll.ts`); a sideways one scrolls it as any horizontal viewport.
    let viewport = ops.wire_viewport(viewport, wheel_at, slot, scroll_key, false).child(list);
    // Leaving the strip releases any mouse-close tab width hold (`tab-strip-widths.ts:74`).
    let strip = ops.wire_strip(tab_strip_base(prep.keys), pane);
    let strip = strip.children(frozen);
    let strip = if prep.frozen > 0 && has_rest {
        strip.child(el().w(1.0).h(18.0).fill(p.border))
    } else {
        strip
    };
    let viewport = has_rest.then_some(viewport);
    let add_btn = ops.wire_add(add_tab_button_face(p, prep.keys, prep.menu_open), pane);
    let trailing = if pane == SessionPane::Bottom {
        Some(ops.wire_trailing(bottom_hide_button_face(p), true))
    } else if reserve_toggle {
        let slot = side_toggle_slot_face(prep.toggle_in_strip);
        Some(if prep.toggle_in_strip { ops.wire_trailing(slot, false) } else { slot })
    } else {
        None
    };
    let end_slots = host.panel_end_slots(p, session_id, pane);
    let bar = assemble_tab_bar(p, prep.keys, viewport, scroll_content, fades, strip, add_btn, compact, end_slots, trailing);
    if pane == SessionPane::Side && !compact && host.panel_header_window_drag() { bar.window_drag_thresholded() } else { bar }
}

#[inline(never)]
fn compact_grip_face(
    p: &Pal,
    keys: &'static PaneKeys,
    entry: &ResolvedEntry,
    active: bool,
    focused: bool,
) -> El {
    let mut grip = with_prefixed_key("side-compact-tab-", &safe_id(&entry.key), |k| el().key(k))
        .role("tab")
        .focusable(true)
        .focus_selected(active)
        .a11y_selected(active)
        .focus_inset(p);
    if active {
        grip = grip.controls(keys.panel).landmark_entry();
    }
    let mut grip = grip
        .label(entry.tab.title.clone())
        .help(entry.tab.file.as_ref().unwrap_or(&entry.tab.title).clone())
        .size(22.0, 22.0)
        .radius(5.0)
        .center()
        .hover(p.hover)
        .press(p.pressed);
    if let Some(glyph) = &entry.tab.icon {
        grip = grip.child(icon(glyph, 13.0).color(if focused { p.text } else { p.muted }));
    } else {
        grip = grip.child(text("•").font(TAB_SMALL).color(p.muted));
    }
    grip
}

#[inline(never)]
fn compact_close_face(p: &Pal, key: &str, title: &str) -> El {
    let close_word = opencode_i18n::t!("common.close");
    let btn = with_prefixed_key("side-compact-close-", &safe_id(key), |k| {
        strip_icon_btn(p, k, close_word, 20.0, 4.0)
    });
    let btn = if title.is_empty() {
        btn
    } else {
        btn.label(format!("{close_word} {title}"))
    };
    btn.help(close_word)
        .child(icon(&ic::CLOSE, 12.0).color(p.icon_muted))
}

#[inline(never)]
fn compact_bar_frame(keys: &'static PaneKeys, grip: Option<El>, close: Option<El>) -> El {
    let tabs = grip.map(|g| row().key(keys.compact_tab_list).role("tablist").child(g));
    row()
        .w_full()
        .h(crate::width::COMPACT_SIDE_BAR_H)
        .px(4.0)
        .gap(2.0)
        .center()
        .children(tabs)
        .children(close)
}

/// Sleek narrow header bar for a compact vertical Side tape (`<= 88 pt` wide): keeps the
/// active tab draggable between panes plus a direct close button without overflowing.
pub(super) fn compact_side_bar<H: PanelsHost + 'static>(
    _host: &H,
    p: &Pal,
    pane: SessionPane,
    entries: &[&ResolvedEntry],
    pane_active: Option<&str>,
    shown_new_id: Option<&str>,
    focused: bool,
) -> El {
    let keys = pane_keys(pane);
    let entry = pane_active
        .and_then(|k| entries.iter().find(|e| e.key == k).copied())
        .or_else(|| entries.first().copied());
    let Some(entry) = entry else {
        return compact_bar_frame(keys, None, None);
    };
    let active = shown_new_id.is_none() && pane_active == Some(entry.key.as_str());
    let (drag_key, drag_title, close_key, menu_key) = (
        entry.key.clone(),
        entry.tab.title.clone(),
        entry.key.clone(),
        entry.key.clone(),
    );
    let draggable = !entry.frozen && !entry.tab.pinned && entry.tab.draggable;
    let grip = compact_grip_face(p, keys, entry, active, focused)
        .on_secondary_press(move |s: &mut H, ev: PointerPress, tx: &mut Tx| {
            on_open_tab_menu(s, &menu_key, ev, tx)
        })
        .on_drag(move |s: &mut H, d: &mut Drag, tx: &mut Tx| {
            side_tab_gesture(s, &drag_key, &drag_title, draggable, focused, d, tx);
        });
    let close = entry.tab.can_close().then(|| {
        compact_close_face(p, &entry.key, &entry.tab.title)
            .on_press(move |s: &mut H, tx: &mut Tx| close_side_tab(s, &close_key, tx))
    });
    compact_bar_frame(keys, Some(grip), close)
}

fn strip_icon_btn(p: &Pal, key: &str, label: &'static str, size: f32, radius: f32) -> El {
    el().key(key)
        .role("button")
        .label_static(label)
        .size(size, size)
        .radius(radius)
        .center()
        .hover(p.hover)
        .press(p.pressed)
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
        tx.live_only();
        return;
    };
    if w <= was_w {
        tx.live_only();
        return;
    }
    tx.scroll_to(
        laid_key.to_owned(),
        if !was_lead && lead { 0.0 } else { w },
        0.0,
    );
}

fn on_strip_wheel(
    offset: f32,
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
        offset + if dy < 0.0 { 50.0 } else { -50.0 },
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
        static FADES: std::cell::RefCell<VecDeque<((usize, usize), [Live<f32>; 2])>> =
            const { std::cell::RefCell::new(VecDeque::new()) };
    }
    FADES.with_borrow_mut(|entries| {
        if let Some((_, pair)) = entries.iter().find(|(k, _)| *k == key) {
            return pair.clone();
        }
        if entries.len() >= CAP {
            entries.pop_front();
        }
        let pair = [Live::new(0.0), Live::new(0.0)];
        entries.push_back((key, pair.clone()));
        pair
    })
}
