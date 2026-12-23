use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::time::Duration;

use rune::time::Instant;
use rune::{GesturePhase, MagnifyEvent, Mods, WheelEvent};

use super::SurfaceImeStamp;
use crate::client::BrowserHost;
use crate::protocol::HostMsg;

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

#[derive(Clone, Copy)]
pub(super) enum WheelZoom {
    Step(i32),
    Consumed,
    Blocked,
    Scroll,
}

#[inline]
fn is_zoom_wheel_mods(mods: Mods) -> bool {
    !mods.alt
        && if cfg!(target_os = "macos") {
            mods.cmd && !mods.ctrl
        } else {
            mods.ctrl && !mods.logo
        }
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
    #[inline]
    fn ime_host_key(&self) -> usize {
        Arc::as_ptr(&self.shared).addr()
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

    pub(super) fn is_surface_ime_focused(&self, key: &str, tab_id: u64) -> bool {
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

    pub(super) fn set_surface_ime_focused(&mut self, key: &str, tab_id: u64, focused: bool) {
        if !focused {
            self.clear_suppressed_keys();
        }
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

    pub(super) fn zoom_step_for_wheel(&self, tab_id: u64, w: WheelEvent, z: f32) -> WheelZoom {
        if self
            .tab(tab_id)
            .is_some_and(|t| t.prompts.has_blocking_modal())
        {
            self.reset_zoom_wheel(tab_id);
            return if is_zoom_wheel_mods(w.mods) {
                WheelZoom::Consumed
            } else {
                WheelZoom::Blocked
            };
        }
        if !is_zoom_wheel_mods(w.mods) {
            self.reset_zoom_wheel(tab_id);
            return WheelZoom::Scroll;
        }
        if w.cancelled || w.phase == GesturePhase::Ended {
            self.reset_zoom_wheel(tab_id);
            return WheelZoom::Consumed;
        }
        if w.phase == GesturePhase::Began {
            self.reset_zoom_wheel(tab_id);
        }
        if !w.momentum && w.dy.is_finite() && w.dy != 0.0 {
            let step_units = if w.notch && !w.precise {
                w.dy.signum()
            } else if let Some(ticks) = w.ticks.filter(|&t| t != 0.0) {
                ticks
            } else {
                (w.dy * z) / ZOOM_WHEEL_POINTS
            };
            return match self.accumulate_zoom_wheel(tab_id, step_units) {
                Some(dir) => WheelZoom::Step(dir),
                None => WheelZoom::Consumed,
            };
        }
        WheelZoom::Consumed
    }

    pub(super) fn zoom_step_for_magnify(&self, tab_id: u64, m: MagnifyEvent) -> Option<i32> {
        if self
            .tab(tab_id)
            .is_some_and(|t| t.prompts.has_blocking_modal())
            || m.cancelled
            || m.phase == GesturePhase::Ended
        {
            self.reset_zoom_wheel(tab_id);
            return None;
        }
        if m.phase == GesturePhase::Began {
            self.reset_zoom_wheel(tab_id);
        }
        if m.delta.is_finite() && m.delta != 0.0 {
            let step_units = (1.0 + m.delta).max(0.01).ln() / 1.2_f32.ln();
            self.accumulate_zoom_wheel(tab_id, step_units)
        } else {
            None
        }
    }

    pub(super) fn accumulate_zoom_wheel(&self, tab_id: u64, step_units: f32) -> Option<i32> {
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

    /// Clears any accumulated partial pinch or zoom-wheel delta for `tab_id`.
    pub fn reset_zoom_wheel(&self, tab_id: u64) {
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

    pub(super) fn surface_ime_rect(&self, tab_id: u64, viewport_pt: (f32, f32), view_zoom: f32) -> (f32, f32, f32, f32) {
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
