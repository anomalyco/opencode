//! The one-line Rune element that shows a tab's frames and forwards its input.

mod drag;
mod ime;
mod viewport;

use std::cell::RefCell;
use std::sync::Arc;

use rune::{
    Align, Cursor, Drag, El, Key, KeyEvent, MagnifyEvent, Phase, PointerButton, PointerEvent, Tx,
    WheelEvent, el,
};

use crate::client::{BrowserHost, KeyForward};
use crate::frame::{self, TabSurface};
use crate::protocol::{HostMsg, PointerBtn, pack_mods};

pub(crate) use self::drag::DragSlot;
use self::drag::{ActiveDrag, SecondaryUpStamp};
use self::ime::WheelZoom;

#[derive(Clone, Copy, Default, PartialEq)]
struct HoveredCursor {
    surface_id: u64,
    tab_id: Option<u64>,
    applied: Option<Cursor>,
}

pub(super) const HOVER_CAP: usize = 32;

thread_local! {
    /// Per-host hovered browser tab and last cursor applied via `Tx::set_cursor` so cursor-only
    /// engine `TabUpdate`s update the OS cursor directly without invalidating `Dep::Browser` or
    /// rebuilding the browser plugin surface.
    static HOVERED_CURSORS: RefCell<Vec<(usize, HoveredCursor)>> = const { RefCell::new(Vec::new()) };
}

#[inline]
fn hover_host_key(host: &BrowserHost) -> usize {
    std::ptr::from_ref(host) as usize
}

#[inline]
fn desired_tab_cursor(host: &BrowserHost, tab_id: u64) -> Option<Cursor> {
    host.tab(tab_id)
        .filter(|t| !t.prompts.has_blocking_modal() && !t.residency().is_hibernated())
        .map(|t| t.cursor.to_rune())
}

#[inline]
fn hovered_cursor_snapshot(key: usize) -> Option<HoveredCursor> {
    HOVERED_CURSORS.with_borrow(|entries| entries.iter().find(|(k, _)| *k == key).map(|(_, st)| *st))
}

fn retarget_hovered_surface(host: &BrowserHost, surface_id: u64, tab_id: u64) -> bool {
    let key = hover_host_key(host);
    HOVERED_CURSORS.with_borrow_mut(|entries| {
        let Some((_, st)) = entries.iter_mut().find(|(k, _)| *k == key) else {
            return false;
        };
        if st.surface_id != surface_id || st.tab_id == Some(tab_id) {
            return false;
        }
        st.tab_id = Some(tab_id);
        true
    })
}

fn note_hovered_tab(host: &BrowserHost, surface_id: u64, tab_id: u64, tx: &mut Tx) {
    let desired = desired_tab_cursor(host, tab_id);
    let key = hover_host_key(host);
    let update = HOVERED_CURSORS.with_borrow_mut(|entries| {
        if let Some(pos) = entries.iter().position(|(k, _)| *k == key) {
            let st = &mut entries[pos].1;
            if let Some(cursor) = desired {
                st.surface_id = surface_id;
                st.tab_id = Some(tab_id);
                if st.applied != Some(cursor) {
                    st.applied = Some(cursor);
                    return Some(Some(cursor));
                }
            } else if st.surface_id == surface_id {
                let had = st.applied.take().is_some();
                entries.remove(pos);
                return had.then_some(None);
            }
            return None;
        }
        let cursor = desired?;
        if entries.len() >= HOVER_CAP {
            entries.remove(0);
        }
        entries.push((key, HoveredCursor { surface_id, tab_id: Some(tab_id), applied: Some(cursor) }));
        Some(Some(cursor))
    });
    if let Some(cursor) = update {
        tx.set_cursor(cursor);
    }
}

fn clear_hovered_cursor(host: &BrowserHost, surface_id: u64, require_tab: Option<u64>, tx: &mut Tx) {
    let key = hover_host_key(host);
    let clear = HOVERED_CURSORS.with_borrow_mut(|entries| {
        let Some(pos) = entries.iter().position(|(k, _)| *k == key) else {
            return false;
        };
        let st = &mut entries[pos].1;
        if st.surface_id != surface_id || require_tab.is_some_and(|tid| st.tab_id != Some(tid)) {
            return false;
        }
        let had = st.applied.take().is_some();
        entries.remove(pos);
        had
    });
    if clear {
        tx.set_cursor(None);
    }
}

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
#[allow(clippy::too_many_arguments)]
pub(crate) fn wire_osr_pointer_and_keys<S: 'static>(
    node: El,
    surface: &TabSurface,
    surface_id: u64,
    tab_id: u64,
    z: f32,
    access: fn(&mut S) -> &mut BrowserHost,
    target: OsrTarget<S>,
) -> El {
    wire_osr_pointer_and_keys_inner(node, surface, surface_id, tab_id, z, None, access, target, true)
}

#[allow(clippy::too_many_arguments)]
fn wire_osr_pointer_and_keys_inner<S: 'static>(
    node: El,
    surface: &TabSurface,
    surface_id: u64,
    tab_id: u64,
    z: f32,
    read: Option<fn(&S) -> &BrowserHost>,
    access: fn(&mut S) -> &mut BrowserHost,
    target: OsrTarget<S>,
    capture_wheel: bool,
) -> El {
    let is_popup = matches!(target, OsrTarget::Popup);
    let slot = if is_popup { DragSlot::Popup(surface_id) } else { DragSlot::Tab(surface_id) };
    frame::draw(node, surface)
        .surface_anchor(Align::Start, Align::Start)
        .surface_unscaled(!surface.is_downscaled())
        .on_pointer_move_local(move |s: &mut S, p: PointerEvent, tx| {
            let host: &BrowserHost = match read {
                Some(r) => r(s),
                None => access(s),
            };
            if !is_popup {
                if host.tab(tab_id).is_some_and(|t| t.prompts.has_blocking_modal()) {
                    clear_hovered_cursor(host, surface_id, None, tx);
                    return;
                }
                note_hovered_tab(host, surface_id, tab_id, tx);
            }
            // `on_drag(Phase::Move)` already forwards every move while this surface holds a drag.
            if !drag::is_dragging(host, slot, tab_id) {
                host.send_mouse_move(tab_id, p.x * z, p.y * z, pack_mods(tx.mods()), false);
            }
            tx.live_only();
        })
        .on_hover_change(move |s: &mut S, inside: bool, tx| {
            let host: &BrowserHost = match read {
                Some(r) => r(s),
                None => access(s),
            };
            if inside {
                if !is_popup {
                    note_hovered_tab(host, surface_id, tab_id, tx);
                }
            } else {
                let mods = if is_popup { 0 } else { pack_mods(tx.mods()) };
                host.send_mouse_move(tab_id, -1.0, -1.0, mods, true);
                if !is_popup {
                    clear_hovered_cursor(host, surface_id, None, tx);
                }
            }
            tx.live_only();
        })
        .on_drag(move |s: &mut S, d: &mut Drag, tx| {
            let modal = {
                let host: &BrowserHost = match read {
                    Some(r) => r(s),
                    None => access(s),
                };
                !is_popup && host.tab(tab_id).is_some_and(|t| t.prompts.has_blocking_modal())
            };
            let (mods, btn, x, y) = (pack_mods(tx.mods()), PointerBtn::from(tx.button()), d.x * z, d.y * z);
            match d.phase {
                Phase::Down => {
                    if modal { return; }
                    match target {
                        OsrTarget::Tab { pressed } => pressed(s, tab_id),
                        OsrTarget::Popup => access(s).set_popup_focused(true),
                    }
                    let host = access(s);
                    if !is_popup && let Some(t) = host.tab_mut(tab_id) {
                        t.prompts.record_document_input();
                    }
                    if matches!(btn, PointerBtn::Primary | PointerBtn::Secondary) {
                        host.set_surface_ime_anchor(tab_id, d.x, d.y);
                    }
                    // Pinned Rune holds only one `pointer.press` at a time, so `prev` only occurs
                    // after a lost release (not independent chording); release its original tab.
                    if let Some(prev) = drag::begin(host, slot, ActiveDrag { tab_id, button: btn, x, y, mods }) {
                        host.send_mouse_button(prev.tab_id, prev.x, prev.y, prev.button, true, 1, prev.mods);
                    }
                    host.send_mouse_button(tab_id, x, y, btn, false, d.clicks, mods);
                }
                Phase::Move => {
                    let host: &BrowserHost = match read {
                        Some(r) => r(s),
                        None => access(s),
                    };
                    if !modal && drag::move_to(host, slot, tab_id, x, y, mods) {
                        host.send_mouse_move(tab_id, x, y, mods, false);
                    }
                    tx.live_only();
                }
                Phase::Up => {
                    let host: &BrowserHost = match read {
                        Some(r) => r(s),
                        None => access(s),
                    };
                    // Always release a button we previously pressed, even if a modal opened mid-drag.
                    let stamp = (!d.cancelled()).then(|| SecondaryUpStamp::from_drag(d, tx));
                    if let Some(held) = drag::finish(host, slot, tab_id, btn, stamp) {
                        let (rx, ry, rmods, clicks) = if held.tab_id == tab_id {
                            (x, y, mods, d.clicks)
                        } else {
                            (held.x, held.y, held.mods, 1)
                        };
                        host.send_mouse_button(held.tab_id, rx, ry, held.button, true, clicks, rmods);
                    }
                    tx.live_only();
                }
            }
        })
        .on_wheel(move |s: &mut S, w: WheelEvent, tx| {
            if !capture_wheel { return false; }
            let step_dir = if !is_popup {
                let host: &BrowserHost = match read {
                    Some(r) => r(s),
                    None => access(s),
                };
                match host.zoom_step_for_wheel(tab_id, w, z) {
                    WheelZoom::Step(dir) => Some(dir),
                    WheelZoom::Consumed => {
                        tx.live_only();
                        return true;
                    }
                    WheelZoom::Blocked => return false,
                    WheelZoom::Scroll => None,
                }
            } else {
                None
            };
            if let Some(dir) = step_dir {
                access(s).step_zoom(tab_id, dir);
                return true;
            }
            if !is_popup && read.is_none() {
                access(s).note_wheel_scroll(tab_id);
            }
            let host: &BrowserHost = match read {
                Some(r) => r(s),
                None => access(s),
            };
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
            let out = host.forward_key(tab_id, ev, true, tx, true);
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
            match access(s).forward_key(tab_id, ev, false, tx, true) {
                KeyForward::Ignored => false,
                KeyForward::Forwarded | KeyForward::PasteHost => {
                    tx.live_only();
                    true
                }
                KeyForward::StateChanged => true,
            }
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

    /// True when a hovered tab's engine cursor differs from the last cursor pushed via
    /// `Tx::set_cursor`, so non-`Tx` poll paths (`App::poll_browser`) wake the window once.
    pub fn has_pending_hovered_cursor_update(&self) -> bool {
        self.has_pending_hovered_cursor_update_with(false, |_| true)
    }

    /// Visibility- and occlusion-aware counterpart to [`Self::has_pending_hovered_cursor_update`],
    /// matching [`Self::sync_hovered_cursor`] so occluded or hidden tabs with an active override
    /// immediately report pending and wake polling to clear `Tx::set_cursor`.
    pub fn has_pending_hovered_cursor_update_with(
        &self,
        occluded: bool,
        is_visible: impl FnOnce(u64) -> bool,
    ) -> bool {
        let key = hover_host_key(self);
        let Some(snapshot) = hovered_cursor_snapshot(key) else {
            return false;
        };
        let mut checked_visibility = false;
        let desired = snapshot.tab_id.and_then(|tid| {
            if occluded {
                return None;
            }
            desired_tab_cursor(self, tid).filter(|_| {
                checked_visibility = true;
                is_visible(tid)
            })
        });
        if checked_visibility {
            let Some(cur) = hovered_cursor_snapshot(key) else {
                return false;
            };
            if cur.surface_id != snapshot.surface_id || cur.tab_id != snapshot.tab_id {
                return true;
            }
            return cur.applied != desired;
        }
        snapshot.applied != desired
    }

    /// Pushes any updated engine cursor for the currently hovered browser tab directly to Rune's
    /// OS cursor override (`Tx::set_cursor`) without invalidating `Dep::Browser` or rebuilding the
    /// browser surface. Clears the override when occluded, hibernated, or hidden.
    pub fn sync_hovered_cursor(&self, tx: &mut Tx, occluded: bool, is_visible: impl FnOnce(u64) -> bool) {
        let key = hover_host_key(self);
        let Some(snapshot) = hovered_cursor_snapshot(key) else {
            return;
        };
        let desired = snapshot.tab_id.and_then(|tid| {
            if occluded {
                return None;
            }
            desired_tab_cursor(self, tid).filter(|_| is_visible(tid))
        });
        let update = HOVERED_CURSORS.with_borrow_mut(|entries| {
            let pos = entries.iter().position(|(k, _)| *k == key)?;
            let st = &mut entries[pos].1;
            // Revalidate after releasing the borrow across `is_visible` so a re-entrant mutation
            // is never overwritten using a stale desired cursor.
            if *st != snapshot {
                return None;
            }
            match desired {
                Some(cursor) => {
                    if st.applied != Some(cursor) {
                        st.applied = Some(cursor);
                        Some(Some(cursor))
                    } else {
                        None
                    }
                }
                None => {
                    let had = st.applied.take().is_some();
                    entries.remove(pos);
                    had.then_some(None)
                }
            }
        });
        if let Some(cursor) = update {
            tx.set_cursor(cursor);
        }
    }

    /// The page's surface element. `scale` is the window's backing scale and `view_zoom` how many
    /// window points one layout point of this element covers (the app's own zoom). The page gets
    /// a viewport in window points, so it renders at its own zoom, not the app's. Frames draw
    /// one texel per device pixel from the top-left corner, so while the element resizes the
    /// last frame holds still, with the parent's fill in any gap, until one at the new size lands.
    /// `pressed` runs as any button goes down on the page, so the app can note that the keyboard
    /// is in it now (the page's own focus never reaches the app).
    /// `surface_id` uniquely identifies this mounted surface instance independently of `key` so
    /// simultaneous panes sharing a static `El::key` cannot clear each other's hovered cursor
    /// override, while in-place tab switches on the same slot keep the same `surface_id`.
    #[allow(clippy::too_many_arguments)]
    pub fn surface_el<S: 'static>(
        &self,
        key: impl Into<String>,
        surface_id: u64,
        tab_id: u64,
        scale: f32,
        view_zoom: f32,
        access: fn(&mut S) -> &mut BrowserHost,
        pressed: fn(&mut S, u64),
    ) -> El {
        self.surface_el_inner(key.into(), surface_id, tab_id, scale, view_zoom, None, access, None, pressed, true)
    }

    /// Like [`Self::surface_el`], using read-only `read` on pointer move, hover, wheel, drag move,
    /// magnify, and unchanged layout ticks so high-frequency input never triggers `DerefMut` on an
    /// enclosing `Tracked` cell.
    #[allow(clippy::too_many_arguments)]
    pub fn surface_el_with_read<S: 'static>(
        &self,
        key: impl Into<String>,
        surface_id: u64,
        tab_id: u64,
        scale: f32,
        view_zoom: f32,
        read: fn(&S) -> &BrowserHost,
        access: fn(&mut S) -> &mut BrowserHost,
        pressed: fn(&mut S, u64),
    ) -> El {
        self.surface_el_inner(key.into(), surface_id, tab_id, scale, view_zoom, Some(read), access, None, pressed, true)
    }

    /// Like [`Self::surface_el_with_read`], wrapping non-semantic viewport sync mutations in
    /// `sync_layout` so callers can absorb the resulting `Tracked` version bump.
    #[allow(clippy::too_many_arguments, clippy::type_complexity)]
    pub fn surface_el_with_read_and_layout<S: 'static>(
        &self, key: impl Into<String>, surface_id: u64, tab_id: u64, scale: f32, view_zoom: f32,
        read: fn(&S) -> &BrowserHost, access: fn(&mut S) -> &mut BrowserHost,
        sync_layout: fn(&mut S, &mut dyn FnMut(&mut BrowserHost)), pressed: fn(&mut S, u64),
    ) -> El {
        self.surface_el_inner(key.into(), surface_id, tab_id, scale, view_zoom, Some(read), access, Some(sync_layout), pressed, true)
    }

    /// Embedded pages shorter than their scroll container may leave wheel input to their parent.
    #[allow(clippy::too_many_arguments)]
    pub fn surface_el_with_read_and_wheel<S: 'static>(
        &self, key: impl Into<String>, surface_id: u64, tab_id: u64, scale: f32, view_zoom: f32,
        read: fn(&S) -> &BrowserHost, access: fn(&mut S) -> &mut BrowserHost, pressed: fn(&mut S, u64),
        capture_wheel: bool,
    ) -> El {
        self.surface_el_inner(key.into(), surface_id, tab_id, scale, view_zoom, Some(read), access, None, pressed, capture_wheel)
    }

    #[allow(clippy::too_many_arguments, clippy::type_complexity)]
    fn surface_el_inner<S: 'static>(
        &self,
        key_str: String,
        surface_id: u64,
        tab_id: u64,
        scale: f32,
        view_zoom: f32,
        read: Option<fn(&S) -> &BrowserHost>,
        access: fn(&mut S) -> &mut BrowserHost,
        sync_layout: Option<fn(&mut S, &mut dyn FnMut(&mut BrowserHost))>,
        pressed: fn(&mut S, u64),
        capture_wheel: bool,
    ) -> El {
        let (z, slot) = (view_zoom.max(0.01), DragSlot::Tab(surface_id));
        self.retarget_surface_drag(slot, tab_id);
        if retarget_hovered_surface(self, surface_id, tab_id)
            && let Some(w) = &self.waker
        {
            w();
        }
        let Some(tab) = self.tab(tab_id) else {
            self.release_surface_drag(slot);
            return el().key(key_str);
        };
        let drawn_rect = self.bind_surface_drawn_rect(tab_id, scale, z);
        let host_key = self.viewport_host_key();
        let probe_drawn = read.is_none().then(|| self.shared_probe.clone());
        let probe_layout = probe_drawn.clone();
        let focus_key: Arc<str> = Arc::from(key_str.as_str());
        let unmount_key = Arc::clone(&focus_key);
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
            .pointer_buttons([PointerButton::Middle, PointerButton::Secondary])
            .children(ime_child);
        wire_osr_pointer_and_keys_inner(
            page,
            &tab.surface,
            surface_id,
            tab_id,
            z,
            read,
            access,
            OsrTarget::Tab { pressed },
            capture_wheel,
        )
            .on_focus_change(move |s: &mut S, focused: bool, _tx| {
                access(s).set_surface_ime_focused(&focus_key, tab_id, focused);
            })
            .on_unmount(move |s: &mut S, tx| {
                let host: &BrowserHost = match read {
                    Some(r) => r(s),
                    None => access(s),
                };
                host.release_surface_drag(slot);
                let require_tab = tx.is_hovered(&unmount_key).then_some(tab_id);
                clear_hovered_cursor(host, surface_id, require_tab, tx);
                tx.live_only();
            })
            // Under `Feedback::Quiet`, `live_width` reflow writes `Node::target`, so Rune treats the
            // move as layout feedback and suppresses `on_drawn_layout_tx`; `drawn_rect_into` backs it
            // with a rest-only poll fallback while `on_drawn_layout_tx` handles open-feedback rest.
            .drawn_rect_into(&drawn_rect)
            .on_drawn_layout_tx(move |s: &mut S, rect, tx| {
                viewport::on_surface_layout(s, host_key, probe_drawn.as_ref(), read, access, sync_layout, (tab_id, scale, z, false), rect, tx);
            })
            .on_layout_tx(move |s: &mut S, rect, tx| {
                viewport::on_surface_layout(s, host_key, probe_layout.as_ref(), read, access, sync_layout, (tab_id, scale, z, true), rect, tx);
            })
            .on_secondary_press_local(move |s: &mut S, p: PointerEvent, tx| {
                let stamp = SecondaryUpStamp::from_pointer(&p, tx);
                if tx.press_clicks() > 0 && {
                    let host: &BrowserHost = match read {
                        Some(r) => r(s),
                        None => access(s),
                    };
                    drag::consume_secondary_up(host, slot, tab_id, stamp)
                } {
                    tx.live_only();
                    return;
                }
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
                // Reaches here for Menu/Shift+F10, Windows `DismissRepost`, and chorded clicks
                // where pinned Rune rejected `secondary_drag_down` while another button was held.
                for up in [false, true] {
                    host.send_mouse_button(tab_id, p.x * z, p.y * z, PointerBtn::Secondary, up, 1, mods);
                }
            })
            // Trackpad/touchscreen pinches on every platform (including macOS) and Ctrl + wheel
            // off macOS step the page's zoom presets (`chromium.ts:289` `zoom-changed`), leaving
            // the window's own pinch zoom alone (including while a blocking page modal is open).
            // Deltas accumulate per tab so smooth-scroll / trackpad pinch gestures step at most one
            // preset per notch threshold instead of blasting from 100% to 25% / 500%. Because
            // `apps/browser-engine` has no unhandled-wheel round-trip, `browser-pane` stays
            // authoritative for zoom so CEF, `SiteZoom`, `Ctrl+0`, and the zoom pill stay in sync.
            .on_magnify(move |s: &mut S, m: MagnifyEvent, tx| {
                let step_dir = {
                    let host: &BrowserHost = match read {
                        Some(r) => r(s),
                        None => access(s),
                    };
                    host.zoom_step_for_magnify(tab_id, m)
                };
                if let Some(dir) = step_dir {
                    access(s).step_zoom(tab_id, dir);
                    return true;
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
        self.record_synced_viewport(tab_id);
    }

    fn send_mouse_move(&self, tab_id: u64, x: f32, y: f32, mods: u8, leave: bool) {
        self.send(HostMsg::MouseMove { tab_id, x, y, mods, leave });
    }

    /// Stable per-host key for scoping process-wide thread-local surface state across windows.
    #[inline]
    pub fn host_key(&self) -> usize {
        self.viewport_host_key()
    }

    pub(crate) fn retarget_surface_drag(&self, slot: DragSlot, tab_id: u64) {
        if let Some(held) = drag::retarget(self, slot, tab_id) {
            self.send_mouse_button(held.tab_id, held.x, held.y, held.button, true, 1, held.mods);
        }
    }

    pub(crate) fn release_surface_drag(&self, slot: DragSlot) {
        if let Some(held) = drag::release(self, slot) {
            self.send_mouse_button(held.tab_id, held.x, held.y, held.button, true, 1, held.mods);
        }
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

    /// Forwards a wheel event to an embedded surface from an auxiliary window, stepping page zoom
    /// on `Cmd+wheel` (macOS) or `Ctrl+wheel` (other platforms) to match `surface_el`.
    pub fn embed_wheel(&mut self, tab_id: u64, w: WheelEvent) {
        if self.tab(tab_id).is_none() {
            return;
        }
        match self.zoom_step_for_wheel(tab_id, w, 1.0) {
            WheelZoom::Step(dir) => self.step_zoom(tab_id, dir),
            WheelZoom::Consumed | WheelZoom::Blocked => {}
            WheelZoom::Scroll => {
                self.note_wheel_scroll(tab_id);
                self.send_wheel(tab_id, w.x, w.y, w.dx, w.dy, pack_mods(w.mods));
            }
        }
    }

    /// Forwards a pinch or `Ctrl+wheel` magnify event to an embedded surface from an auxiliary
    /// window, stepping page zoom to match `surface_el`.
    pub fn embed_magnify(&mut self, tab_id: u64, m: MagnifyEvent) {
        if self.tab(tab_id).is_some()
            && let Some(dir) = self.zoom_step_for_magnify(tab_id, m)
        {
            self.step_zoom(tab_id, dir);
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
    pub fn embed_key(&mut self, tab_id: u64, ev: &KeyEvent, down: bool, tx: &Tx) -> EmbedKeyOutcome {
        if self.tab(tab_id).is_none() {
            return EmbedKeyOutcome::Ignored;
        }
        match self.forward_key(tab_id, ev, down, tx, false) {
            KeyForward::Ignored => EmbedKeyOutcome::Ignored,
            KeyForward::Forwarded | KeyForward::StateChanged => EmbedKeyOutcome::Handled,
            KeyForward::PasteHost => EmbedKeyOutcome::PasteHost,
        }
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
