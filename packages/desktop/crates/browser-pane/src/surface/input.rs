//! Non-generic OSR surface preparation and input-forwarding helpers invoked by the thin
//! generic `<S: 'static>` event-handler closures in `surface.rs`.

use std::sync::Arc;

use rune::{
    Align, Cursor, Drag, El, Key, KeyEvent, MagnifyEvent, PointerButton, PointerEvent, Tx,
    WheelEvent, el,
};

use crate::client::{BrowserHost, KeyForward};
use crate::frame::{self, TabSurface};
use crate::machine::EngineProbe;
use crate::protocol::{PointerBtn, pack_mods};

use super::drag::{self, ActiveDrag, DragSlot, SecondaryUpStamp};
use super::ime::WheelZoom;
use super::{clear_hovered_cursor, note_hovered_tab, retarget_hovered_surface};

/// Concrete identity and coordinate scaling for one mounted OSR surface.
#[derive(Clone, Copy)]
pub(super) struct OsrSpec {
    pub surface_id: u64,
    pub tab_id: u64,
    pub z: f32,
    pub is_popup: bool,
    pub slot: DragSlot,
}

impl OsrSpec {
    #[inline]
    pub(super) fn new(surface_id: u64, tab_id: u64, z: f32, is_popup: bool) -> Self {
        let slot = if is_popup { DragSlot::Popup(surface_id) } else { DragSlot::Tab(surface_id) };
        Self { surface_id, tab_id, z, is_popup, slot }
    }
}

/// Prepared non-generic surface payload returned by [`prepare_surface`].
pub(super) struct PreparedSurface<'a> {
    pub surface: &'a TabSurface,
    pub cursor: Cursor,
    pub spec: OsrSpec,
    pub drawn_rect: rune::Live<[f32; 4]>,
    pub host_key: usize,
    pub probe_drawn: Option<EngineProbe>,
    pub focus_key: Arc<str>,
    pub page: El,
}

/// Outcome of classifying a wheel event against the tab's zoom accumulator.
pub(super) enum WheelStep {
    Done(bool),
    Zoom(i32),
    Scroll,
}

#[inline(never)]
pub(super) fn attach_surface(node: El, surface: &TabSurface) -> El {
    frame::draw(node, surface)
        .surface_anchor(Align::Start, Align::Start)
        .surface_unscaled(!surface.is_downscaled())
}

#[inline(never)]
pub(super) fn prepare_surface(
    host: &BrowserHost,
    key_str: String,
    surface_id: u64,
    tab_id: u64,
    scale: f32,
    view_zoom: f32,
    use_probe: bool,
) -> Result<PreparedSurface<'_>, String> {
    let spec = OsrSpec::new(surface_id, tab_id, view_zoom.max(0.01), false);
    host.retarget_surface_drag(spec.slot, tab_id);
    if retarget_hovered_surface(host, surface_id, tab_id)
        && let Some(w) = &host.waker
    {
        w();
    }
    let Some(tab) = host.tab(tab_id) else {
        host.release_surface_drag(spec.slot);
        return Err(key_str);
    };
    let drawn_rect = host.bind_surface_drawn_rect(tab_id, scale, spec.z);
    let host_key = host.viewport_host_key();
    let probe_drawn = use_probe.then(|| host.shared_probe.clone());
    let focus_key: Arc<str> = Arc::from(key_str.as_str());
    let ime_child = (host.is_surface_ime_focused(&key_str, tab_id)
        && !tab.prompts.has_blocking_modal())
    .then(|| {
        let (x, y, w, h) = host.surface_ime_rect(tab_id, tab.viewport_pt, spec.z);
        el().key(format!("{key_str}-ime")).absolute(x, y).size(w, h).a11y_hidden().ime_cursor()
    });
    let page = el()
        .key(key_str)
        .grow(1.0)
        .min_w(0.0)
        .min_h(0.0)
        .w_full()
        .focusable(true)
        // The engine takes the primary, middle and secondary buttons (CEF has no others): a
        // Back or Forward press would reach the page as a primary click on what's under it.
        .pointer_buttons([PointerButton::Middle, PointerButton::Secondary])
        .children(ime_child);
    Ok(PreparedSurface {
        surface: &tab.surface,
        cursor: tab.cursor.to_rune(),
        spec,
        drawn_rect,
        host_key,
        probe_drawn,
        focus_key,
        page,
    })
}

#[inline(never)]
pub(super) fn has_blocking_modal(host: &BrowserHost, tab_id: u64) -> bool {
    host.tab(tab_id).is_some_and(|t| t.prompts.has_blocking_modal())
}

#[inline(never)]
pub(super) fn is_modal_blocked(host: &BrowserHost, spec: OsrSpec) -> bool {
    !spec.is_popup && has_blocking_modal(host, spec.tab_id)
}

#[inline(never)]
pub(super) fn pointer_move(host: &BrowserHost, spec: OsrSpec, p: PointerEvent, tx: &mut Tx) {
    if !spec.is_popup {
        if has_blocking_modal(host, spec.tab_id) {
            clear_hovered_cursor(host, spec.surface_id, None, tx);
            return;
        }
        note_hovered_tab(host, spec.surface_id, spec.tab_id, tx);
    }
    // `on_drag(Phase::Move)` already forwards every move while this surface holds a drag.
    if !drag::is_dragging(host, spec.slot, spec.tab_id) {
        host.send_mouse_move(spec.tab_id, p.x * spec.z, p.y * spec.z, pack_mods(tx.mods()), false);
    }
    tx.live_only();
}

#[inline(never)]
pub(super) fn hover_change(host: &BrowserHost, spec: OsrSpec, inside: bool, tx: &mut Tx) {
    if inside {
        if !spec.is_popup {
            note_hovered_tab(host, spec.surface_id, spec.tab_id, tx);
        }
    } else {
        let mods = if spec.is_popup { 0 } else { pack_mods(tx.mods()) };
        host.send_mouse_move(spec.tab_id, -1.0, -1.0, mods, true);
        if !spec.is_popup {
            clear_hovered_cursor(host, spec.surface_id, None, tx);
        }
    }
    tx.live_only();
}

#[inline(never)]
pub(super) fn drag_down(host: &mut BrowserHost, spec: OsrSpec, d: &Drag, tx: &Tx) {
    let (mods, btn, x, y) = (pack_mods(tx.mods()), PointerBtn::from(tx.button()), d.x * spec.z, d.y * spec.z);
    if !spec.is_popup && let Some(t) = host.tab_mut(spec.tab_id) {
        t.prompts.record_document_input();
    }
    if matches!(btn, PointerBtn::Primary | PointerBtn::Secondary) {
        host.set_surface_ime_anchor(spec.tab_id, d.x, d.y);
    }
    // Pinned Rune holds only one `pointer.press` at a time, so `prev` only occurs
    // after a lost release (not independent chording); release its original tab.
    if let Some(prev) = drag::begin(host, spec.slot, ActiveDrag { tab_id: spec.tab_id, button: btn, x, y, mods }) {
        host.send_mouse_button(prev.tab_id, prev.x, prev.y, prev.button, true, 1, prev.mods);
    }
    host.send_mouse_button(spec.tab_id, x, y, btn, false, d.clicks, mods);
}

#[inline(never)]
pub(super) fn drag_move(host: &BrowserHost, spec: OsrSpec, modal: bool, d: &Drag, tx: &mut Tx) {
    let (mods, x, y) = (pack_mods(tx.mods()), d.x * spec.z, d.y * spec.z);
    if !modal && drag::move_to(host, spec.slot, spec.tab_id, x, y, mods) {
        host.send_mouse_move(spec.tab_id, x, y, mods, false);
    }
    tx.live_only();
}

#[inline(never)]
pub(super) fn drag_up(host: &BrowserHost, spec: OsrSpec, d: &Drag, tx: &mut Tx) {
    let (mods, btn, x, y) = (pack_mods(tx.mods()), PointerBtn::from(tx.button()), d.x * spec.z, d.y * spec.z);
    // Always release a button we previously pressed, even if a modal opened mid-drag.
    let stamp = (!d.cancelled()).then(|| SecondaryUpStamp::from_drag(d, tx));
    if let Some(held) = drag::finish(host, spec.slot, spec.tab_id, btn, stamp) {
        let (rx, ry, rmods, clicks) = if held.tab_id == spec.tab_id {
            (x, y, mods, d.clicks)
        } else {
            (held.x, held.y, held.mods, 1)
        };
        host.send_mouse_button(held.tab_id, rx, ry, held.button, true, clicks, rmods);
    }
    tx.live_only();
}

#[inline(never)]
pub(super) fn wheel_prepare(
    host: &BrowserHost,
    tab_id: u64,
    z: f32,
    w: WheelEvent,
    tx: &mut Tx,
) -> WheelStep {
    match host.zoom_step_for_wheel(tab_id, w, z) {
        WheelZoom::Step(dir) => WheelStep::Zoom(dir),
        WheelZoom::Consumed => {
            tx.live_only();
            WheelStep::Done(true)
        }
        WheelZoom::Blocked => WheelStep::Done(false),
        WheelZoom::Scroll => WheelStep::Scroll,
    }
}

#[inline(never)]
pub(super) fn wheel_send(host: &BrowserHost, tab_id: u64, z: f32, w: WheelEvent, tx: &mut Tx) -> bool {
    host.send_wheel(tab_id, w.x * z, w.y * z, w.dx, w.dy, pack_mods(w.mods));
    tx.live_only();
    true
}

fn is_scroll_key(key: &Key) -> bool {
    match key {
        Key::PageUp | Key::PageDown | Key::Home | Key::End | Key::Up | Key::Down => true,
        Key::Text(s) => s == " ",
        _ => false,
    }
}

#[inline(never)]
pub(super) fn key_down(
    host: &mut BrowserHost,
    tab_id: u64,
    is_popup: bool,
    ev: &KeyEvent,
    tx: &mut Tx,
) -> Option<bool> {
    if is_popup && ev.key == Key::Escape {
        host.close_extension_popup();
        return Some(true);
    }
    let out = host.forward_key(tab_id, ev, true, tx, true);
    if !is_popup && !matches!(out, KeyForward::Ignored) && let Some(t) = host.tab_mut(tab_id) {
        t.prompts.record_document_input();
        if matches!(out, KeyForward::Forwarded) && is_scroll_key(&ev.key) {
            t.surface.luma().note_scroll();
        }
    }
    match out {
        KeyForward::Ignored => Some(false),
        KeyForward::Forwarded => {
            tx.live_only();
            Some(true)
        }
        KeyForward::StateChanged => Some(true),
        KeyForward::PasteHost => None,
    }
}

#[inline(never)]
pub(super) fn key_up(host: &mut BrowserHost, tab_id: u64, ev: &KeyEvent, tx: &mut Tx) -> bool {
    match host.forward_key(tab_id, ev, false, tx, true) {
        KeyForward::Ignored => false,
        KeyForward::Forwarded | KeyForward::PasteHost => {
            tx.live_only();
            true
        }
        KeyForward::StateChanged => true,
    }
}

#[inline(never)]
pub(super) fn unmount(host: &BrowserHost, spec: OsrSpec, unmount_key: &str, tx: &mut Tx) {
    host.release_surface_drag(spec.slot);
    let require_tab = tx.is_hovered(unmount_key).then_some(spec.tab_id);
    clear_hovered_cursor(host, spec.surface_id, require_tab, tx);
    tx.live_only();
}

#[inline(never)]
pub(super) fn consume_secondary_up(
    host: &BrowserHost,
    spec: OsrSpec,
    p: &PointerEvent,
    tx: &mut Tx,
) -> bool {
    let stamp = SecondaryUpStamp::from_pointer(p, tx);
    if drag::consume_secondary_up(host, spec.slot, spec.tab_id, stamp) {
        tx.live_only();
        return true;
    }
    false
}

#[inline(never)]
pub(super) fn secondary_press(host: &mut BrowserHost, tab_id: u64, z: f32, p: &PointerEvent, tx: &Tx) {
    let mods = pack_mods(tx.mods());
    if let Some(t) = host.tab_mut(tab_id) {
        t.prompts.record_document_input();
    }
    host.set_surface_ime_anchor(tab_id, p.x, p.y);
    // Reaches here for Menu/Shift+F10, Windows `DismissRepost`, and chorded clicks
    // where pinned Rune rejected `secondary_drag_down` while another button was held.
    for up in [false, true] {
        host.send_mouse_button(tab_id, p.x * z, p.y * z, PointerBtn::Secondary, up, 1, mods);
    }
}

#[inline(never)]
pub(super) fn magnify_step(host: &BrowserHost, tab_id: u64, m: MagnifyEvent, tx: &mut Tx) -> Option<i32> {
    let step_dir = host.zoom_step_for_magnify(tab_id, m);
    if step_dir.is_none() {
        tx.live_only();
    }
    step_dir
}
