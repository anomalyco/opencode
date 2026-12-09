//! The one-line Rune element that shows a tab's frames and forwards its input.

use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use rune::{Align, Drag, El, KeyEvent, MagnifyEvent, Phase, PointerButton, PointerEvent, WheelEvent, el};

use crate::client::BrowserHost;
use crate::protocol::{HostMsg, PointerBtn, pack_mods};

/// Size in surface-local layout points of the invisible `El::ime_cursor` anchor.
const IME_CARET_W: f32 = 2.0;
const IME_CARET_H: f32 = 18.0;
const MAX_IME_HOSTS: usize = 32;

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
}

thread_local! {
    static SURFACE_IME: RefCell<Vec<(usize, HostImeState)>> = const { RefCell::new(Vec::new()) };
}

fn with_host_ime<R>(host_key: usize, f: impl FnOnce(Option<&HostImeState>) -> R) -> R {
    SURFACE_IME.with_borrow(|entries| {
        let found = entries.iter().find(|(k, _)| *k == host_key).map(|(_, st)| st);
        f(found)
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
        let key_str = key.into();
        let Some(tab) = self.tab(tab_id) else {
            return el().key(key_str);
        };
        let focus_key = key_str.clone();
        let ime_child = (self.is_surface_ime_focused(&key_str, tab_id)
            && !tab.prompts.has_blocking_modal())
        .then(|| {
            let (x, y, w, h) = self.surface_ime_rect(tab_id, tab.viewport_pt, z);
            el().key(format!("{key_str}-ime"))
                .absolute(x, y)
                .size(w, h)
                .a11y_hidden()
                .ime_cursor()
        });
        let page = el().key(key_str)
            .grow(1.0)
            .min_w(0.0)
            .min_h(0.0)
            .w_full()
            .focusable(true)
            .cursor(tab.cursor.to_rune())
            // The engine takes the primary, middle and secondary buttons (CEF has no others): a
            // Back or Forward press would reach the page as a primary click on what's under it.
            .pointer_buttons([PointerButton::Middle])
            .children(ime_child);
        crate::frame::draw(page, &tab.surface)
            .surface_anchor(Align::Start, Align::Start)
            .surface_unscaled(true)
            .on_focus_change(move |s: &mut S, focused: bool, _tx| {
                access(s).set_surface_ime_focused(&focus_key, tab_id, focused);
            })
            .on_layout_tx(move |s: &mut S, [x, y, w, h], tx| {
                let width_pt = (w * z).max(1.0);
                let height_pt = (h * z).max(1.0);
                let sc = scale.max(1.0);
                let host = access(s);
                host.last_viewport = ((width_pt, height_pt), scale.max(1.0));
                let connected = host.is_connected();
                let mut should_send = false;
                if let Some(t) = host.tabs.iter_mut().find(|t| t.id == tab_id) {
                    t.surface_origin = (x, y);
                    t.view_zoom = z;
                    t.viewport_pt = (width_pt, height_pt);
                    t.scale = sc;
                    let changed = t.sent_resize.is_none_or(|(pw, ph, ps)| {
                        (pw - width_pt).abs() > 0.5
                            || (ph - height_pt).abs() > 0.5
                            || (ps - sc).abs() > 0.01
                    });
                    if connected && changed {
                        t.sent_resize = Some((width_pt, height_pt, sc));
                        should_send = true;
                    }
                }
                if should_send {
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
            .on_pointer_move_local(move |s: &mut S, p: PointerEvent, tx| {
                let host = access(s);
                if host.tab(tab_id).is_some_and(|t| t.prompts.has_blocking_modal()) {
                    return;
                }
                host.send(HostMsg::MouseMove {
                    tab_id,
                    x: p.x * z,
                    y: p.y * z,
                    mods: pack_mods(tx.mods()),
                    leave: false,
                });
                tx.live_only();
            })
            .on_hover_change(move |s: &mut S, inside: bool, tx| {
                if !inside {
                    access(s).send(HostMsg::MouseMove {
                        tab_id,
                        x: -1.0,
                        y: -1.0,
                        mods: pack_mods(tx.mods()),
                        leave: true,
                    });
                }
                tx.live_only();
            })
            .on_drag(move |s: &mut S, d: &mut Drag, tx| {
                if access(s).tab(tab_id).is_some_and(|t| t.prompts.has_blocking_modal()) {
                    return;
                }
                let mods = pack_mods(tx.mods());
                let btn = PointerBtn::from(tx.button());
                if d.phase == Phase::Down {
                    pressed(s, tab_id);
                }
                let host = access(s);
                if d.phase == Phase::Down {
                    if let Some(t) = host.tabs.iter_mut().find(|t| t.id == tab_id) {
                        t.prompts.record_document_input();
                    }
                    if matches!(btn, PointerBtn::Primary) {
                        host.set_surface_ime_anchor(tab_id, d.x, d.y);
                    }
                }
                match d.phase {
                    Phase::Down => host.send(HostMsg::MouseButton {
                        tab_id,
                        x: d.x * z,
                        y: d.y * z,
                        button: btn,
                        up: false,
                        clicks: d.clicks.clamp(1, 3),
                        mods,
                    }),
                    Phase::Move => {
                        host.send(HostMsg::MouseMove {
                            tab_id,
                            x: d.x * z,
                            y: d.y * z,
                            mods,
                            leave: false,
                        });
                        tx.live_only();
                    }
                    Phase::Up => {
                        host.send(HostMsg::MouseButton {
                            tab_id,
                            x: d.x * z,
                            y: d.y * z,
                            button: btn,
                            up: true,
                            clicks: d.clicks.clamp(1, 3),
                            mods,
                        });
                        tx.live_only();
                    }
                }
            })
            .on_secondary_press_local(move |s: &mut S, p: PointerEvent, tx| {
                if access(s).tab(tab_id).is_some_and(|t| t.prompts.has_blocking_modal()) {
                    return;
                }
                let mods = pack_mods(tx.mods());
                pressed(s, tab_id);
                let host = access(s);
                if let Some(t) = host.tabs.iter_mut().find(|t| t.id == tab_id) {
                    t.prompts.record_document_input();
                }
                host.set_surface_ime_anchor(tab_id, p.x, p.y);
                for up in [false, true] {
                    host.send(HostMsg::MouseButton {
                        tab_id,
                        x: p.x * z,
                        y: p.y * z,
                        button: PointerBtn::Secondary,
                        up,
                        clicks: 1,
                        mods,
                    });
                }
            })
            .on_wheel(move |s: &mut S, w: WheelEvent, tx| {
                let host = access(s);
                if host.tab(tab_id).is_some_and(|t| t.prompts.has_blocking_modal()) {
                    return false;
                }
                let zoom_mod = if cfg!(target_os = "macos") { w.mods.cmd && !w.mods.ctrl } else { w.mods.ctrl && !w.mods.cmd };
                if zoom_mod && !w.mods.alt && w.dy.abs() > 0.0 {
                    host.step_zoom(tab_id, if w.dy > 0.0 { 1 } else { -1 });
                    return true;
                }
                host.note_wheel_scroll(tab_id);
                host.send(HostMsg::Wheel {
                    tab_id,
                    x: w.x * z,
                    y: w.y * z,
                    dx: w.dx,
                    dy: w.dy,
                    mods: pack_mods(w.mods),
                });
                tx.live_only();
                true
            })
            // Ctrl + wheel (and off macOS a pinch, which arrives as one) steps the page's zoom
            // presets (`chromium.ts:289` `zoom-changed`), leaving the window's own pinch zoom alone.
            // A macOS pinch gesture is no `zoom-changed` in Electron, so it goes on to the window.
            .on_magnify(move |s: &mut S, m: MagnifyEvent, _tx| {
                if cfg!(target_os = "macos") && !m.wheel {
                    return false;
                }
                let host = access(s);
                if host.tab(tab_id).is_some_and(|t| t.prompts.has_blocking_modal()) {
                    return false;
                }
                if m.delta.abs() > 0.0 {
                    host.step_zoom(tab_id, if m.delta > 0.0 { 1 } else { -1 });
                }
                true
            })
            .on_key(move |s: &mut S, ev: &KeyEvent, tx| {
                let host = access(s);
                match host.forward_key(tab_id, ev, true) {
                    crate::client::KeyForward::Ignored => false,
                    crate::client::KeyForward::Forwarded => {
                        if let Some(t) = host.tabs.iter_mut().find(|t| t.id == tab_id) {
                            t.prompts.record_document_input();
                        }
                        tx.live_only();
                        true
                    }
                    crate::client::KeyForward::StateChanged => {
                        if let Some(t) = host.tabs.iter_mut().find(|t| t.id == tab_id) {
                            t.prompts.record_document_input();
                        }
                        true
                    }
                    crate::client::KeyForward::PasteHost => {
                        if let Some(t) = host.tabs.iter_mut().find(|t| t.id == tab_id) {
                            t.prompts.record_document_input();
                        }
                        tx.read_clipboard(move |s: &mut S, content, _| {
                            access(s).paste_host_clipboard(tab_id, content.text());
                        });
                        tx.live_only();
                        true
                    }
                }
            })
            .on_key_up(move |s: &mut S, ev: &KeyEvent, tx| {
                match access(s).forward_key(tab_id, ev, false) {
                    crate::client::KeyForward::Ignored => false,
                    crate::client::KeyForward::Forwarded | crate::client::KeyForward::PasteHost => {
                        tx.live_only();
                        true
                    }
                    crate::client::KeyForward::StateChanged => true,
                }
            })
    }

    /// Updates layout bounds and notifies the engine for an embedded surface rendered in another
    /// window (for example a plugin auxiliary window forwarding input to its parent's host).
    pub fn embed_resize(&mut self, tab_id: u64, width_pt: f32, height_pt: f32, scale: f32) {
        let width_pt = width_pt.max(1.0);
        let height_pt = height_pt.max(1.0);
        let sc = scale.max(1.0);
        let connected = self.is_connected();
        let mut should_send = false;
        if let Some(t) = self.tabs.iter_mut().find(|t| t.id == tab_id) {
            t.viewport_pt = (width_pt, height_pt);
            t.scale = sc;
            let changed = t.sent_resize.is_none_or(|(pw, ph, ps)| {
                (pw - width_pt).abs() > 0.5 || (ph - height_pt).abs() > 0.5 || (ps - sc).abs() > 0.01
            });
            if connected && changed {
                t.sent_resize = Some((width_pt, height_pt, sc));
                should_send = true;
            }
        }
        if should_send {
            self.send(HostMsg::Resize { tab_id, width_pt, height_pt, scale: sc });
        }
    }

    /// Forwards a pointer move to an embedded surface from an auxiliary window.
    pub fn embed_mouse_move(&mut self, tab_id: u64, x: f32, y: f32, mods: rune::Mods, leave: bool) {
        if self.tab(tab_id).is_none() {
            return;
        }
        self.send(HostMsg::MouseMove { tab_id, x, y, mods: pack_mods(mods), leave });
    }

    /// Forwards a pointer button press/release to an embedded surface from an auxiliary window.
    pub fn embed_mouse_button(
        &mut self,
        tab_id: u64,
        x: f32,
        y: f32,
        button: PointerButton,
        up: bool,
        clicks: u32,
        mods: rune::Mods,
    ) {
        if self.tab(tab_id).is_none() {
            return;
        }
        self.send(HostMsg::MouseButton {
            tab_id,
            x,
            y,
            button: PointerBtn::from(button),
            up,
            clicks: clicks.clamp(1, 3),
            mods: pack_mods(mods),
        });
    }

    /// Forwards a wheel event to an embedded surface from an auxiliary window.
    pub fn embed_wheel(&mut self, tab_id: u64, x: f32, y: f32, dx: f32, dy: f32, mods: rune::Mods) {
        if self.tab(tab_id).is_none() {
            return;
        }
        self.note_wheel_scroll(tab_id);
        self.send(HostMsg::Wheel { tab_id, x, y, dx, dy, mods: pack_mods(mods) });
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
        let Some(tab) = self.tabs.iter().find(|t| t.id == tab_id) else {
            return;
        };
        match (self.waker.clone(), aux_waker) {
            (Some(parent), Some(aux)) => {
                let combined: rune::Waker = std::sync::Arc::new(move || {
                    parent();
                    aux();
                });
                crate::frame::wake_window(&tab.surface, &combined);
            }
            (None, Some(aux)) => crate::frame::wake_window(&tab.surface, &aux),
            (Some(parent), None) => crate::frame::wake_window(&tab.surface, &parent),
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
            crate::client::KeyForward::Ignored => EmbedKeyOutcome::Ignored,
            crate::client::KeyForward::Forwarded | crate::client::KeyForward::StateChanged => {
                EmbedKeyOutcome::Handled
            }
            crate::client::KeyForward::PasteHost => EmbedKeyOutcome::PasteHost,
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

    fn is_surface_ime_focused(&self, key: &str, tab_id: u64) -> bool {
        if key == "browser-surface" && self.popup_focused() {
            return false;
        }
        with_host_ime(self.ime_host_key(), |st| {
            let Some((k, tid)) = st.and_then(|s| s.focused.as_ref()) else {
                return false;
            };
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

    /// Snapshot of IME focus, click anchor, and live CEF caret rect for hashing inside plugin
    /// surface version stamps so updates rebuild the cached `El::ime_cursor`.
    pub fn surface_ime_stamp(&self, key: &str, tab_id: u64) -> SurfaceImeStamp {
        let focused = self.is_surface_ime_focused(key, tab_id);
        with_host_ime(self.ime_host_key(), |st| SurfaceImeStamp {
            focused,
            anchor: st.and_then(|s| s.anchors.get(&tab_id).copied()),
            rect: st.and_then(|s| s.rects.get(&tab_id).copied()),
        })
    }

    /// Version stamp for the open extension popup's IME focus, click anchor, and live caret rect.
    pub fn popup_ime_stamp(&self) -> SurfaceImeStamp {
        let focused = self.popup_focused();
        let Some(tab_id) = self.popup_tab_id() else {
            return SurfaceImeStamp { focused, anchor: None, rect: None };
        };
        with_host_ime(self.ime_host_key(), |st| SurfaceImeStamp {
            focused,
            anchor: st.and_then(|s| s.anchors.get(&tab_id).copied()),
            rect: st.and_then(|s| s.rects.get(&tab_id).copied()),
        })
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
            st.anchors.retain(|&id, _| self.tab_alive_for_ime(id));
            st.rects.retain(|&id, _| self.tab_alive_for_ime(id));
            st.composing.retain(|&id| self.tab_alive_for_ime(id));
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
            st.anchors.retain(|&id, _| self.tab_alive_for_ime(id));
            st.rects.retain(|&id, _| self.tab_alive_for_ime(id));
            st.anchors.insert(tab_id, pt);
            // Clear the previous field's engine rect so the fresh click anchors until CEF reports again.
            st.rects.remove(&tab_id);
        });
    }

    pub(crate) fn set_surface_ime_rect(
        &self,
        tab_id: u64,
        x: i32,
        y: i32,
        width: u32,
        height: u32,
    ) -> bool {
        if height == 0 || !self.tab_alive_for_ime(tab_id) {
            return false;
        }
        let rect = (x.max(0), y.max(0), width, height);
        with_host_ime_mut(self.ime_host_key(), |st| {
            st.rects.retain(|&id, _| self.tab_alive_for_ime(id));
            st.rects.insert(tab_id, rect) != Some(rect)
        })
    }

    pub(crate) fn clear_tab_ime(&self, tab_id: u64) {
        with_host_ime_mut(self.ime_host_key(), |st| {
            st.anchors.remove(&tab_id);
            st.rects.remove(&tab_id);
            st.composing.remove(&tab_id);
        });
    }

    pub(crate) fn clear_all_ime_rects(&self) {
        with_host_ime_mut(self.ime_host_key(), |st| {
            st.rects.clear();
            st.composing.clear();
        });
    }

    fn surface_ime_rect(
        &self,
        tab_id: u64,
        viewport_pt: (f32, f32),
        view_zoom: f32,
    ) -> (f32, f32, f32, f32) {
        let z = view_zoom.max(0.01);
        let (surf_w, surf_h) = (viewport_pt.0 / z, viewport_pt.1 / z);
        let live = with_host_ime(self.ime_host_key(), |st| {
            st.and_then(|s| s.rects.get(&tab_id).copied())
        });
        if let Some((rx, ry, rw, rh)) = live {
            let mut w = (rw as f32 / z).max(IME_CARET_W);
            let mut h = (rh as f32 / z).max(1.0);
            let mut x = (rx as f32 / z).max(0.0);
            let mut y = (ry as f32 / z).max(0.0);
            if surf_w > 0.0 && surf_h > 0.0 {
                w = w.min(surf_w);
                h = h.min(surf_h);
                x = x.clamp(0.0, (surf_w - w).max(0.0));
                y = y.clamp(0.0, (surf_h - h).max(0.0));
            }
            return (x, y, w, h);
        }
        let Some((ax, ay)) = with_host_ime(self.ime_host_key(), |st| {
            st.and_then(|s| s.anchors.get(&tab_id).copied())
        }) else {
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

    fn dispatch_tab_ime(&mut self, tab_id: u64, ime: &rune::Ime) -> bool {
        let host_key = self.ime_host_key();
        match ime {
            rune::Ime::Commit(s) => {
                let was_composing = with_host_ime_mut(host_key, |st| st.composing.remove(&tab_id));
                if s.is_empty() {
                    if was_composing {
                        self.send(HostMsg::Ime { tab_id, commit: None, preedit: Some(String::new()) });
                        return true;
                    }
                    return false;
                }
                if let Some(t) = self.tabs.iter_mut().find(|t| t.id == tab_id) {
                    t.prompts.record_document_input();
                }
                self.send(HostMsg::Ime { tab_id, commit: Some(s.clone()), preedit: None });
                true
            }
            rune::Ime::Preedit(s, ..) => {
                if s.is_empty() {
                    // Wayland's text-input protocol replies to cursor-area updates with an empty
                    // preedit; skip idle no-op cancellations and avoid spurious frame commits.
                    let was_composing = with_host_ime_mut(host_key, |st| st.composing.remove(&tab_id));
                    if was_composing {
                        self.send(HostMsg::Ime { tab_id, commit: None, preedit: Some(String::new()) });
                        return true;
                    }
                    return false;
                }
                with_host_ime_mut(host_key, |st| {
                    st.composing.insert(tab_id);
                });
                self.send(HostMsg::Ime { tab_id, commit: None, preedit: Some(s.clone()) });
                true
            }
            rune::Ime::Disabled => {
                if with_host_ime_mut(host_key, |st| st.composing.remove(&tab_id)) {
                    self.send(HostMsg::Ime { tab_id, commit: None, preedit: Some(String::new()) });
                }
                false
            }
            _ => false,
        }
    }

    fn ime_target(&self, tab_id: u64) -> Option<u64> {
        if let Some(popup_id) = self.popup_tab_id().filter(|_| self.popup_focused()) {
            Some(popup_id)
        } else if self.tab(tab_id).is_some() {
            Some(tab_id)
        } else {
            None
        }
    }

    /// Whether forwarding `ime` to `tab_id` sends or clears composition state.
    pub fn tab_ime_needs_dispatch(&self, tab_id: u64, ime: &rune::Ime) -> bool {
        if !self.tab_alive_for_ime(tab_id) {
            return false;
        }
        let composing = || {
            with_host_ime(self.ime_host_key(), |st| {
                st.is_some_and(|s| s.composing.contains(&tab_id))
            })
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
        let Some(target) = self.ime_target(tab_id) else {
            return false;
        };
        self.dispatch_tab_ime(target, ime)
    }

    /// Forwards IME composition/commit to an embedded surface.
    pub fn embed_ime(&mut self, tab_id: u64, ime: &rune::Ime) -> bool {
        if self.tab(tab_id).is_none() {
            return false;
        }
        self.dispatch_tab_ime(tab_id, ime)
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
