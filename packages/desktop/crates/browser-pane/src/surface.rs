//! The one-line Rune element that shows a tab's frames and forwards its input.

use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::time::Duration;

use rune::time::Instant;
use rune::{
    Align, Drag, El, GesturePhase, Key, KeyEvent, MagnifyEvent, Phase, PointerButton, PointerEvent,
    WheelEvent, el,
};

use crate::client::{BrowserHost, KeyForward};
use crate::frame::{self, TabSurface};
use crate::protocol::{HostMsg, PointerBtn, pack_mods};

/// Size in surface-local layout points of the invisible `El::ime_cursor` anchor.
const IME_CARET_W: f32 = 2.0;
const IME_CARET_H: f32 = 18.0;
const MAX_IME_HOSTS: usize = 32;
/// Window points of pixel-precise `Ctrl/Cmd+wheel` scroll per zoom preset step (matches macOS
/// `LINE_POINTS` and Rune's `PINCH_WHEEL * (1.2 - 1.0)`).
const ZOOM_WHEEL_POINTS: f32 = 40.0;
/// Idle gap after which a partial zoom-wheel gesture accumulator resets.
const ZOOM_WHEEL_IDLE: Duration = Duration::from_millis(300);
/// Tolerance below `1.0` notch so `f32` round-trip of `ln(1.2^-1) / ln(1.2)` fires on one notch.
const ZOOM_STEP_THRESHOLD: f32 = 0.999;

/// Target kind for shared OSR pointer, wheel, and keyboard input forwarding.
pub(crate) enum OsrTarget<S> {
    Tab { pressed: fn(&mut S, u64) },
    Popup,
}

impl<S> Copy for OsrTarget<S> {}
impl<S> Clone for OsrTarget<S> {
    fn clone(&self) -> Self {
        *self
    }
}

/// Wires an OSR [`TabSurface`] onto `node` with shared pointer, drag, wheel, and key forwarding
/// for both main browser tabs (`OsrTarget::Tab`) and anchored extension popups (`OsrTarget::Popup`).
pub(crate) fn wire_osr_pointer_and_keys<S: 'static>(
    node: El,
    surface: &TabSurface,
    tab_id: u64,
    z: f32,
    access: fn(&mut S) -> &mut BrowserHost,
    target: OsrTarget<S>,
) -> El {
    let is_popup = matches!(target, OsrTarget::Popup);
    frame::draw(node, surface)
        .surface_anchor(Align::Start, Align::Start)
        .surface_unscaled(true)
        .on_pointer_move_local(move |s: &mut S, p: PointerEvent, tx| {
            let host = access(s);
            if !is_popup && host.tab(tab_id).is_some_and(|t| t.prompts.has_blocking_modal()) {
                return;
            }
            host.send_mouse_move(tab_id, p.x * z, p.y * z, pack_mods(tx.mods()), false);
            tx.live_only();
        })
        .on_hover_change(move |s: &mut S, inside: bool, tx| {
            if !inside {
                let mods = if is_popup { 0 } else { pack_mods(tx.mods()) };
                access(s).send_mouse_move(tab_id, -1.0, -1.0, mods, true);
            }
            tx.live_only();
        })
        .on_drag(move |s: &mut S, d: &mut Drag, tx| {
            if !is_popup && access(s).tab(tab_id).is_some_and(|t| t.prompts.has_blocking_modal()) {
                return;
            }
            let (mods, btn) = (pack_mods(tx.mods()), PointerBtn::from(tx.button()));
            if d.phase == Phase::Down {
                match target {
                    OsrTarget::Tab { pressed } => pressed(s, tab_id),
                    OsrTarget::Popup => access(s).set_popup_focused(true),
                }
            }
            let host = access(s);
            match d.phase {
                Phase::Down => {
                    if !is_popup && let Some(t) = host.tab_mut(tab_id) {
                        t.prompts.record_document_input();
                    }
                    if matches!(btn, PointerBtn::Primary) {
                        host.set_surface_ime_anchor(tab_id, d.x, d.y);
                    }
                    host.send_mouse_button(tab_id, d.x * z, d.y * z, btn, false, d.clicks, mods);
                }
                Phase::Move => {
                    host.send_mouse_move(tab_id, d.x * z, d.y * z, mods, false);
                    tx.live_only();
                }
                Phase::Up => {
                    host.send_mouse_button(tab_id, d.x * z, d.y * z, btn, true, d.clicks, mods);
                    tx.live_only();
                }
            }
        })
        .on_wheel(move |s: &mut S, w: WheelEvent, tx| {
            let host = access(s);
            if !is_popup {
                if host.tab(tab_id).is_some_and(|t| t.prompts.has_blocking_modal()) {
                    return false;
                }
                let zoom_mod = if cfg!(target_os = "macos") {
                    w.mods.cmd && !w.mods.ctrl
                } else {
                    w.mods.ctrl && !w.mods.logo
                };
                if zoom_mod && !w.mods.alt {
                    if w.cancelled || w.phase == GesturePhase::Ended {
                        host.reset_zoom_wheel(tab_id);
                        tx.live_only();
                        return true;
                    }
                    if w.phase == GesturePhase::Began {
                        host.reset_zoom_wheel(tab_id);
                    }
                    if !w.momentum && w.dy.is_finite() && w.dy != 0.0 {
                        let step_units = if w.notch && !w.precise {
                            w.dy.signum()
                        } else if let Some(ticks) = w.ticks.filter(|&t| t != 0.0) {
                            ticks
                        } else {
                            (w.dy * z) / ZOOM_WHEEL_POINTS
                        };
                        if let Some(dir) = host.accumulate_zoom_wheel(tab_id, step_units) {
                            host.step_zoom(tab_id, dir);
                            return true;
                        }
                    }
                    tx.live_only();
                    return true;
                }
                host.reset_zoom_wheel(tab_id);
                host.note_wheel_scroll(tab_id);
            }
            host.send_wheel(tab_id, w.x * z, w.y * z, w.dx, w.dy, pack_mods(w.mods));
            tx.live_only();
            true
        })
        .on_key(move |s: &mut S, ev: &KeyEvent, tx| {
            if is_popup && ev.key == Key::Escape {
                access(s).close_extension_popup();
                return true;
            }
            let host = access(s);
            let out = host.forward_key(tab_id, ev, true);
            if !is_popup && !matches!(out, KeyForward::Ignored) && let Some(t) = host.tab_mut(tab_id) {
                t.prompts.record_document_input();
            }
            match out {
                KeyForward::Ignored => false,
                KeyForward::Forwarded => {
                    tx.live_only();
                    true
                }
                KeyForward::StateChanged => true,
                KeyForward::PasteHost => {
                    tx.read_clipboard(move |s: &mut S, content, _| {
                        access(s).paste_host_clipboard(tab_id, content.text());
                    });
                    tx.live_only();
                    true
                }
            }
        })
        .on_key_up(move |s: &mut S, ev: &KeyEvent, tx| {
            if is_popup && ev.key == Key::Escape {
                tx.live_only();
                return true;
            }
            match access(s).forward_key(tab_id, ev, false) {
                KeyForward::Ignored => false,
                KeyForward::Forwarded | KeyForward::PasteHost => {
                    tx.live_only();
                    true
                }
                KeyForward::StateChanged => true,
            }
        })
}

#[derive(Clone, Copy)]
struct ZoomWheelAccum {
    tab_id: u64,
    accum: f32,
    last_at: Instant,
}

/// Per-host UI-thread IME focus, click-anchor, live CEF caret-rect, and active-composition tracking.
/// Stored out-of-line keyed by `Arc::as_ptr(&host.shared)` (stable for the lifetime of a
/// `BrowserHost`) so every surface gets an `El::ime_cursor` anchor while focused.
#[derive(Default)]
struct HostImeState {
    focused: Option<(String, u64)>,
    anchors: HashMap<u64, (i32, i32)>,
    /// Live caret/composition bounds from CEF `OnImeCompositionRangeChanged` in view points.
    rects: HashMap<u64, (i32, i32, u32, u32)>,
    composing: HashSet<u64>,
    /// Active tab's accumulated `Ctrl/Cmd+wheel` or pinch zoom delta in notch-equivalent steps.
    zoom_wheel: Option<ZoomWheelAccum>,
}

thread_local! {
    static SURFACE_IME: RefCell<Vec<(usize, HostImeState)>> = const { RefCell::new(Vec::new()) };
}

fn with_host_ime<R>(host_key: usize, f: impl FnOnce(Option<&HostImeState>) -> R) -> R {
    SURFACE_IME.with_borrow(|entries| {
        f(entries.iter().find(|(k, _)| *k == host_key).map(|(_, st)| st))
    })
}

fn with_host_ime_mut<R>(host_key: usize, f: impl FnOnce(&mut HostImeState) -> R) -> R {
    SURFACE_IME.with_borrow_mut(|entries| {
        if let Some(pos) = entries.iter().position(|(k, _)| *k == host_key) {
            return f(&mut entries[pos].1);
        }
        if entries.len() >= MAX_IME_HOSTS {
            entries.remove(0);
        }
        entries.push((host_key, HostImeState::default()));
        f(&mut entries.last_mut().unwrap().1)
    })
}

impl BrowserHost {
    pub fn set_device(&mut self, tab_id: u64, device: Option<crate::device::Device>) {
        let Some(tab) = self.tabs.iter_mut().find(|t| t.id == tab_id) else { return };
        if tab.device == device { return; }
        tab.device = device.clone();
        let scale = device.as_ref().map_or(1.0, |d| d.fit([tab.viewport_pt.0, tab.viewport_pt.1]));
        self.send(HostMsg::Emulate { tab_id, device, scale });
    }

    fn apply_tab_viewport(
        &mut self,
        tab_id: u64,
        origin_zoom: Option<((f32, f32), f32)>,
        width_pt: f32,
        height_pt: f32,
        sc: f32,
    ) -> bool {
        let connected = self.is_connected();
        let Some(t) = self.tabs.iter_mut().find(|t| t.id == tab_id) else {
            return false;
        };
        if let Some((origin, zoom)) = origin_zoom {
            t.surface_origin = origin;
            t.view_zoom = zoom;
        }
        t.viewport_pt = (width_pt, height_pt);
        t.scale = sc;
        let changed = t.sent_resize.is_none_or(|(pw, ph, ps)| {
            (pw - width_pt).abs() > 0.5 || (ph - height_pt).abs() > 0.5 || (ps - sc).abs() > 0.01
        });
        if connected && changed {
            t.sent_resize = Some((width_pt, height_pt, sc));
            true
        } else {
            false
        }
    }

    /// The page's surface element. `scale` is the window's backing scale and `view_zoom` how many
    /// window points one layout point of this element covers (the app's own zoom). The page gets
    /// a viewport in window points, so it renders at its own zoom, not the app's. Frames draw
    /// one texel per device pixel from the top-left corner, so while the element resizes the
    /// last frame holds still, with the parent's fill in any gap, until one at the new size lands.
    /// `pressed` runs as any button goes down on the page, so the app can note that the keyboard
    /// is in it now (the page's own focus never reaches the app).
    pub fn surface_el<S: 'static>(
        &self,
        key: impl Into<String>,
        tab_id: u64,
        scale: f32,
        view_zoom: f32,
        access: fn(&mut S) -> &mut BrowserHost,
        pressed: fn(&mut S, u64),
    ) -> El {
        let z = view_zoom.max(0.01);
        let key_str: String = key.into();
        let Some(tab) = self.tab(tab_id) else {
            return el().key(key_str);
        };
        let focus_key = key_str.clone();
        let ime_child = (self.is_surface_ime_focused(&key_str, tab_id)
            && !tab.prompts.has_blocking_modal())
        .then(|| {
            let (x, y, w, h) = self.surface_ime_rect(tab_id, tab.viewport_pt, z);
            el().key(format!("{key_str}-ime")).absolute(x, y).size(w, h).a11y_hidden().ime_cursor()
        });
        let page = el()
            .key(key_str)
            .grow(1.0).min_w(0.0).min_h(0.0).w_full().focusable(true)
            .cursor(tab.cursor.to_rune())
            // The engine takes the primary, middle and secondary buttons (CEF has no others): a
            // Back or Forward press would reach the page as a primary click on what's under it.
            .pointer_buttons([PointerButton::Middle])
            .children(ime_child);
        wire_osr_pointer_and_keys(page, &tab.surface, tab_id, z, access, OsrTarget::Tab { pressed })
            .on_focus_change(move |s: &mut S, focused: bool, _tx| {
                access(s).set_surface_ime_focused(&focus_key, tab_id, focused);
            })
            .on_layout_tx(move |s: &mut S, [x, y, w, h], tx| {
                let (width_pt, height_pt, sc) = ((w * z).max(1.0), (h * z).max(1.0), scale.max(1.0));
                let host = access(s);
                host.last_viewport = ((width_pt, height_pt), sc);
                if host.apply_tab_viewport(tab_id, Some(((x, y), z)), width_pt, height_pt, sc) {
                    host.send(HostMsg::Resize { tab_id, width_pt, height_pt, scale: sc });
                    if let Some(device) = host.tab(tab_id).and_then(|t| t.device.clone()) {
                        // CEF receives ordinary surface-local input; the CDP metrics scale
                        // maps the composited page to that surface's window points.
                        let scale = device.fit([width_pt, height_pt]);
                        host.send(HostMsg::Emulate { tab_id, device: Some(device), scale });
                    }
                }
                tx.live_only();
            })
            .on_secondary_press_local(move |s: &mut S, p: PointerEvent, tx| {
                if access(s).tab(tab_id).is_some_and(|t| t.prompts.has_blocking_modal()) {
                    return;
                }
                let mods = pack_mods(tx.mods());
                pressed(s, tab_id);
                let host = access(s);
                if let Some(t) = host.tab_mut(tab_id) {
                    t.prompts.record_document_input();
                }
                host.set_surface_ime_anchor(tab_id, p.x, p.y);
                for up in [false, true] {
                    host.send_mouse_button(tab_id, p.x * z, p.y * z, PointerBtn::Secondary, up, 1, mods);
                }
            })
            // Ctrl + wheel (and off macOS a pinch, which arrives as one) steps the page's zoom
            // presets (`chromium.ts:289` `zoom-changed`), leaving the window's own pinch zoom alone.
            // A macOS pinch gesture is no `zoom-changed` in Electron, so it goes on to the window.
            // Deltas accumulate per tab so smooth-scroll / trackpad pinch gestures step at most one
            // preset per notch threshold instead of blasting from 100% to 25% / 500%. Because
            // `apps/browser-engine` has no unhandled-wheel round-trip, `browser-pane` stays
            // authoritative for zoom so CEF, `SiteZoom`, `Ctrl+0`, and the zoom pill stay in sync.
            .on_magnify(move |s: &mut S, m: MagnifyEvent, tx| {
                if cfg!(target_os = "macos") && !m.wheel {
                    return false;
                }
                let host = access(s);
                if host.tab(tab_id).is_some_and(|t| t.prompts.has_blocking_modal()) {
                    return false;
                }
                if m.cancelled || m.phase == GesturePhase::Ended {
                    host.reset_zoom_wheel(tab_id);
                    tx.live_only();
                    return true;
                }
                if m.phase == GesturePhase::Began {
                    host.reset_zoom_wheel(tab_id);
                }
                if m.delta.is_finite() && m.delta != 0.0 {
                    let step_units = (1.0 + m.delta).max(0.01).ln() / 1.2_f32.ln();
                    if let Some(dir) = host.accumulate_zoom_wheel(tab_id, step_units) {
                        host.step_zoom(tab_id, dir);
                        return true;
                    }
                }
                tx.live_only();
                true
            })
    }

    /// Updates layout bounds and notifies the engine for an embedded surface rendered in another
    /// window (for example a plugin auxiliary window forwarding input to its parent's host).
    pub fn embed_resize(&mut self, tab_id: u64, width_pt: f32, height_pt: f32, scale: f32) {
        let (width_pt, height_pt, sc) = (width_pt.max(1.0), height_pt.max(1.0), scale.max(1.0));
        if self.apply_tab_viewport(tab_id, None, width_pt, height_pt, sc) {
            self.send(HostMsg::Resize { tab_id, width_pt, height_pt, scale: sc });
        }
    }

    fn send_mouse_move(&self, tab_id: u64, x: f32, y: f32, mods: u8, leave: bool) {
        self.send(HostMsg::MouseMove { tab_id, x, y, mods, leave });
    }

    #[allow(clippy::too_many_arguments)]
    fn send_mouse_button(&self, tab_id: u64, x: f32, y: f32, button: PointerBtn, up: bool, clicks: u32, mods: u8) {
        self.send(HostMsg::MouseButton { tab_id, x, y, button, up, clicks: clicks.clamp(1, 3), mods });
    }

    fn send_wheel(&self, tab_id: u64, x: f32, y: f32, dx: f32, dy: f32, mods: u8) {
        self.send(HostMsg::Wheel { tab_id, x, y, dx, dy, mods });
    }

    /// Forwards a pointer move to an embedded surface from an auxiliary window.
    pub fn embed_mouse_move(&mut self, tab_id: u64, x: f32, y: f32, mods: rune::Mods, leave: bool) {
        if self.tab(tab_id).is_some() {
            self.send_mouse_move(tab_id, x, y, pack_mods(mods), leave);
        }
    }

    /// Forwards a pointer button press/release to an embedded surface from an auxiliary window.
    #[allow(clippy::too_many_arguments)]
    pub fn embed_mouse_button(&mut self, tab_id: u64, x: f32, y: f32, button: PointerButton, up: bool, clicks: u32, mods: rune::Mods) {
        if self.tab(tab_id).is_some() {
            self.send_mouse_button(tab_id, x, y, PointerBtn::from(button), up, clicks, pack_mods(mods));
        }
    }

    /// Forwards a wheel event to an embedded surface from an auxiliary window.
    pub fn embed_wheel(&mut self, tab_id: u64, x: f32, y: f32, dx: f32, dy: f32, mods: rune::Mods) {
        if self.tab(tab_id).is_some() {
            self.note_wheel_scroll(tab_id);
            self.send_wheel(tab_id, x, y, dx, dy, pack_mods(mods));
        }
    }

    /// Focuses an embed tab inside the browser engine without overwriting `BrowserHost::focused_tab`
    /// (so clicking a plugin `ui.embed` never hijacks `Browser:Active` / user browser tab focus).
    pub fn focus_embed_tab(&mut self, tab_id: u64) {
        if self.tabs.iter().any(|t| t.id == tab_id) {
            self.send(HostMsg::FocusTab { tab_id });
        }
    }

    /// Fans out `NativeSurface` frame wakes for `tab_id` to an auxiliary window waker in addition
    /// to this host's own window waker (or restores the parent-only waker when `None`).
    pub fn set_tab_aux_waker(&mut self, tab_id: u64, aux_waker: Option<rune::Waker>) {
        let Some(tab) = self.tabs.iter().find(|t| t.id == tab_id) else { return };
        match (self.waker.clone(), aux_waker) {
            (Some(parent), Some(aux)) => {
                let combined: rune::Waker = Arc::new(move || {
                    parent();
                    aux();
                });
                frame::wake_window(&tab.surface, &combined);
            }
            (None, Some(aux)) => frame::wake_window(&tab.surface, &aux),
            (Some(parent), None) => frame::wake_window(&tab.surface, &parent),
            (None, None) => {}
        }
    }

    /// Forwards a keyboard event to an embedded surface from an auxiliary window and reports
    /// whether it was consumed or requires a host clipboard paste.
    pub fn embed_key(&mut self, tab_id: u64, ev: &KeyEvent, down: bool) -> EmbedKeyOutcome {
        if self.tab(tab_id).is_none() {
            return EmbedKeyOutcome::Ignored;
        }
        match self.forward_key(tab_id, ev, down) {
            KeyForward::Ignored => EmbedKeyOutcome::Ignored,
            KeyForward::Forwarded | KeyForward::StateChanged => EmbedKeyOutcome::Handled,
            KeyForward::PasteHost => EmbedKeyOutcome::PasteHost,
        }
    }

    #[inline]
    fn ime_host_key(&self) -> usize {
        Arc::as_ptr(&self.shared) as usize
    }

    fn tab_alive_for_ime(&self, tab_id: u64) -> bool {
        self.tabs.iter().any(|t| t.id == tab_id) || self.popup_tab_id() == Some(tab_id)
    }

    fn is_tab_replaced(&self, tid: u64) -> bool {
        self.tab(tid).is_none() || (!self.visible_tabs.is_empty() && !self.visible_tabs.contains(&tid))
    }

    fn prune_stale_ime(&self, st: &mut HostImeState) {
        st.anchors.retain(|&id, _| self.tab_alive_for_ime(id));
        st.rects.retain(|&id, _| self.tab_alive_for_ime(id));
        st.composing.retain(|&id| self.tab_alive_for_ime(id));
    }

    fn is_surface_ime_focused(&self, key: &str, tab_id: u64) -> bool {
        if key == "browser-surface" && self.popup_focused() {
            return false;
        }
        with_host_ime(self.ime_host_key(), |st| {
            let Some((k, tid)) = st.and_then(|s| s.focused.as_ref()) else { return false };
            k == key
                && (*tid == tab_id
                    || (key == "browser-surface"
                        && self.is_tab_replaced(*tid)
                        && self.focused_tab == Some(tab_id)))
        })
    }

    /// Returns the live tab ID whose surface `key` currently owns Rune keyboard focus.
    pub fn focused_surface_tab_id(&self, key: &str) -> Option<u64> {
        with_host_ime(self.ime_host_key(), |st| {
            let (k, tid) = st?.focused.as_ref()?;
            if k != key {
                return None;
            }
            if !self.is_tab_replaced(*tid) {
                Some(*tid)
            } else if key == "browser-surface" {
                self.focused_tab.filter(|&id| self.tab(id).is_some())
            } else {
                None
            }
        })
    }

    /// Whether a surface other than `key` (for example a plugin `ui.embed`) currently owns
    /// Rune keyboard focus on this host.
    pub(crate) fn has_focused_other_surface(&self, key: &str) -> bool {
        with_host_ime(self.ime_host_key(), |st| {
            st.and_then(|s| s.focused.as_ref())
                .is_some_and(|(k, tid)| k != key && !self.is_tab_replaced(*tid))
        })
    }

    fn ime_stamp_for(&self, tab_id: u64, focused: bool) -> SurfaceImeStamp {
        with_host_ime(self.ime_host_key(), |st| SurfaceImeStamp {
            focused,
            anchor: st.and_then(|s| s.anchors.get(&tab_id).copied()),
            rect: st.and_then(|s| s.rects.get(&tab_id).copied()),
        })
    }

    /// Snapshot of IME focus, click anchor, and live CEF caret rect for hashing inside plugin
    /// surface version stamps so updates rebuild the cached `El::ime_cursor`.
    pub fn surface_ime_stamp(&self, key: &str, tab_id: u64) -> SurfaceImeStamp {
        self.ime_stamp_for(tab_id, self.is_surface_ime_focused(key, tab_id))
    }

    /// Version stamp for the open extension popup's IME focus, click anchor, and live caret rect.
    pub fn popup_ime_stamp(&self) -> SurfaceImeStamp {
        let focused = self.popup_focused();
        match self.popup_tab_id() {
            Some(tab_id) => self.ime_stamp_for(tab_id, focused),
            None => SurfaceImeStamp { focused, anchor: None, rect: None },
        }
    }

    /// Surface-local `(x, y, width, height)` in layout points for the open extension popup's
    /// `El::ime_cursor` anchor (live CEF caret rect when available, else last pointer-down fallback).
    pub fn popup_ime_rect(&self, view_zoom: f32) -> (f32, f32, f32, f32) {
        let z = view_zoom.max(0.01);
        let Some((tab_id, w_pt, h_pt)) = self.popup_layout_size() else {
            return (0.0, 0.0, IME_CARET_W, IME_CARET_H);
        };
        self.surface_ime_rect(tab_id, (w_pt * z, h_pt * z), z)
    }

    fn set_surface_ime_focused(&mut self, key: &str, tab_id: u64, focused: bool) {
        let host_key = self.ime_host_key();
        let cancel_tab = with_host_ime_mut(host_key, |st| {
            self.prune_stale_ime(st);
            if focused {
                st.focused = Some((key.to_owned(), tab_id));
                None
            } else {
                let mut cleared = None;
                if let Some((k, tid)) = &st.focused
                    && k == key
                    && (*tid == tab_id || self.is_tab_replaced(*tid))
                {
                    cleared = Some(*tid);
                    st.focused = None;
                }
                if st.composing.remove(&tab_id) {
                    Some(tab_id)
                } else {
                    cleared.filter(|tid| st.composing.remove(tid))
                }
            }
        });
        if let Some(tid) = cancel_tab {
            self.send(HostMsg::Ime { tab_id: tid, commit: None, preedit: Some(String::new()) });
        }
    }

    pub(crate) fn set_surface_ime_anchor(&self, tab_id: u64, x: f32, y: f32) {
        if !(x.is_finite() && y.is_finite()) {
            return;
        }
        let pt = (x.round().max(0.0) as i32, y.round().max(0.0) as i32);
        with_host_ime_mut(self.ime_host_key(), |st| {
            self.prune_stale_ime(st);
            st.anchors.insert(tab_id, pt);
            // Clear the previous field's engine rect so the fresh click anchors until CEF reports again.
            st.rects.remove(&tab_id);
        });
    }

    pub(crate) fn set_surface_ime_rect(&self, tab_id: u64, x: i32, y: i32, width: u32, height: u32) -> bool {
        if height == 0 || !self.tab_alive_for_ime(tab_id) {
            return false;
        }
        let rect = (x.max(0), y.max(0), width, height);
        with_host_ime_mut(self.ime_host_key(), |st| {
            st.rects.retain(|&id, _| self.tab_alive_for_ime(id));
            st.rects.insert(tab_id, rect) != Some(rect)
        })
    }

    fn accumulate_zoom_wheel(&self, tab_id: u64, step_units: f32) -> Option<i32> {
        if !step_units.is_finite() || step_units == 0.0 {
            return None;
        }
        let now = Instant::now();
        with_host_ime_mut(self.ime_host_key(), |st| {
            let mut acc = match st.zoom_wheel {
                Some(prev)
                    if prev.tab_id == tab_id
                        && now.saturating_duration_since(prev.last_at) <= ZOOM_WHEEL_IDLE
                        && (prev.accum == 0.0 || prev.accum.signum() == step_units.signum()) =>
                {
                    prev.accum
                }
                _ => 0.0,
            };
            acc += step_units;
            let step = if acc.abs() >= ZOOM_STEP_THRESHOLD {
                let dir = if acc > 0.0 { 1 } else { -1 };
                let rem = (acc.abs() - 1.0).max(0.0);
                acc = if rem > 0.0 && rem < 1.0 { rem.copysign(acc) } else { 0.0 };
                Some(dir)
            } else {
                None
            };
            st.zoom_wheel = Some(ZoomWheelAccum { tab_id, accum: acc, last_at: now });
            step
        })
    }

    pub(crate) fn reset_zoom_wheel(&self, tab_id: u64) {
        with_host_ime_mut(self.ime_host_key(), |st| {
            if st.zoom_wheel.is_some_and(|z| z.tab_id == tab_id) {
                st.zoom_wheel = None;
            }
        });
    }

    pub(crate) fn clear_tab_ime(&self, tab_id: u64) {
        with_host_ime_mut(self.ime_host_key(), |st| {
            st.anchors.remove(&tab_id);
            st.rects.remove(&tab_id);
            st.composing.remove(&tab_id);
            if st.zoom_wheel.is_some_and(|z| z.tab_id == tab_id) {
                st.zoom_wheel = None;
            }
        });
    }

    pub(crate) fn clear_all_ime_rects(&self) {
        with_host_ime_mut(self.ime_host_key(), |st| {
            st.rects.clear();
            st.composing.clear();
        });
    }

    fn surface_ime_rect(&self, tab_id: u64, viewport_pt: (f32, f32), view_zoom: f32) -> (f32, f32, f32, f32) {
        let z = view_zoom.max(0.01);
        let (surf_w, surf_h) = (viewport_pt.0 / z, viewport_pt.1 / z);
        if let Some((rx, ry, rw, rh)) =
            with_host_ime(self.ime_host_key(), |st| st.and_then(|s| s.rects.get(&tab_id).copied()))
        {
            let (mut w, mut h) = ((rw as f32 / z).max(IME_CARET_W), (rh as f32 / z).max(1.0));
            let (mut x, mut y) = ((rx as f32 / z).max(0.0), (ry as f32 / z).max(0.0));
            if surf_w > 0.0 && surf_h > 0.0 {
                (w, h) = (w.min(surf_w), h.min(surf_h));
                x = x.clamp(0.0, (surf_w - w).max(0.0));
                y = y.clamp(0.0, (surf_h - h).max(0.0));
            }
            return (x, y, w, h);
        }
        let Some((ax, ay)) =
            with_host_ime(self.ime_host_key(), |st| st.and_then(|s| s.anchors.get(&tab_id).copied()))
        else {
            return (0.0, 0.0, IME_CARET_W, IME_CARET_H);
        };
        let (ax, ay) = (ax as f32, (ay as f32 - IME_CARET_H * 0.5).max(0.0));
        let (x, y) = if surf_w > 0.0 && surf_h > 0.0 {
            (ax.clamp(0.0, (surf_w - IME_CARET_W).max(0.0)), ay.clamp(0.0, (surf_h - IME_CARET_H).max(0.0)))
        } else {
            (ax.max(0.0), ay)
        };
        (x, y, IME_CARET_W, IME_CARET_H)
    }

    fn clear_composing(&self, tab_id: u64) -> bool {
        let was_composing = with_host_ime_mut(self.ime_host_key(), |st| st.composing.remove(&tab_id));
        if was_composing {
            self.send(HostMsg::Ime { tab_id, commit: None, preedit: Some(String::new()) });
        }
        was_composing
    }

    fn dispatch_tab_ime(&mut self, tab_id: u64, ime: &rune::Ime) -> bool {
        let host_key = self.ime_host_key();
        match ime {
            rune::Ime::Commit(s) => {
                if s.is_empty() {
                    return self.clear_composing(tab_id);
                }
                with_host_ime_mut(host_key, |st| {
                    st.composing.remove(&tab_id);
                });
                if let Some(t) = self.tab_mut(tab_id) {
                    t.prompts.record_document_input();
                }
                self.send(HostMsg::Ime { tab_id, commit: Some(s.clone()), preedit: None });
                true
            }
            rune::Ime::Preedit(s, ..) => {
                if s.is_empty() {
                    // Wayland's text-input protocol replies to cursor-area updates with an empty
                    // preedit; skip idle no-op cancellations and avoid spurious frame commits.
                    return self.clear_composing(tab_id);
                }
                with_host_ime_mut(host_key, |st| {
                    st.composing.insert(tab_id);
                });
                self.send(HostMsg::Ime { tab_id, commit: None, preedit: Some(s.clone()) });
                true
            }
            rune::Ime::Disabled => {
                self.clear_composing(tab_id);
                false
            }
            _ => false,
        }
    }

    fn ime_target(&self, tab_id: u64) -> Option<u64> {
        self.popup_tab_id()
            .filter(|_| self.popup_focused())
            .or_else(|| self.tab(tab_id).map(|_| tab_id))
    }

    /// Whether forwarding `ime` to `tab_id` sends or clears composition state.
    pub fn tab_ime_needs_dispatch(&self, tab_id: u64, ime: &rune::Ime) -> bool {
        if !self.tab_alive_for_ime(tab_id) {
            return false;
        }
        let composing = || {
            with_host_ime(self.ime_host_key(), |st| st.is_some_and(|s| s.composing.contains(&tab_id)))
        };
        match ime {
            rune::Ime::Commit(s) | rune::Ime::Preedit(s, ..) => !s.is_empty() || composing(),
            rune::Ime::Disabled => composing(),
            _ => false,
        }
    }

    /// Whether `send_tab_ime(tab_id, ime)` has work to forward (avoids bumping `Tracked` on no-ops).
    pub fn send_tab_ime_needs_dispatch(&self, tab_id: u64, ime: &rune::Ime) -> bool {
        self.ime_target(tab_id).is_some_and(|target| self.tab_ime_needs_dispatch(target, ime))
    }

    /// Forwards IME composition/commit to the open focused extension popup, or else to `tab_id`.
    pub fn send_tab_ime(&mut self, tab_id: u64, ime: &rune::Ime) -> bool {
        let Some(target) = self.ime_target(tab_id) else { return false };
        self.dispatch_tab_ime(target, ime)
    }

    /// Forwards IME composition/commit to an embedded surface.
    pub fn embed_ime(&mut self, tab_id: u64, ime: &rune::Ime) -> bool {
        self.tab(tab_id).is_some() && self.dispatch_tab_ime(tab_id, ime)
    }
}

/// Hashable snapshot of a browser surface's IME focus, pointer-down anchor, and live CEF caret rect.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct SurfaceImeStamp {
    pub focused: bool,
    pub anchor: Option<(i32, i32)>,
    pub rect: Option<(i32, i32, u32, u32)>,
}

/// Result of forwarding a keyboard event to a plugin-embedded web surface.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EmbedKeyOutcome {
    Ignored,
    Handled,
    PasteHost,
}