//! Anchored MV3 extension popup bounds, explicit focus/lifecycle state machines, and OSR surface.

use std::sync::PoisonError;

use rune::{El, PointerButton, el};

use crate::client::BrowserHost;
use crate::frame::TabSurface;
use crate::protocol::{ContextKind, HostMsg};
use crate::surface::{DragSlot, OsrTarget, wire_osr_pointer_and_keys};

/// Chrome's minimum and maximum extension popup dimensions in CSS points (`popup.ts:5-7`).
pub const POPUP_MIN_W: u32 = 25;
pub const POPUP_MIN_H: u32 = 25;
pub const POPUP_MAX_W: u32 = 800;
pub const POPUP_MAX_H: u32 = 600;

/// Anchor rectangle in window content points (`popup.ts:16-21`).
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct PopupAnchor {
    pub x: f32,
    pub y: f32,
    pub width: f32,
    pub height: f32,
}

/// Where an extension popup belongs inside the window's content (`popup.ts:16-21`).
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct PopupPlacement {
    pub anchor: PopupAnchor,
    pub top: f32,
    pub page_top: Option<f32>,
    pub rtl: bool,
}

/// Resolved pixel-aligned popup rect in window content points (`popup.ts:32-47`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PopupRect {
    pub x: i32,
    pub y: i32,
    pub width: u32,
    pub height: u32,
}

/// Computes clamped popup bounds within window `content` (`popup.ts:32-47`).
/// Never lets a popup overlap above `anchor.bottom` or `page_top` (the app's own toolbar/bars).
pub fn popup_bounds(placement: PopupPlacement, size: (u32, u32), content: (f32, f32)) -> PopupRect {
    let (cw, ch) = (whole_f(content.0, 1, 16_384), whole_f(content.1, 1, 16_384));
    let width = whole_i(size.0 as i32, POPUP_MIN_W as i32, (POPUP_MAX_W as i32).min(cw));
    let height = whole_i(size.1 as i32, POPUP_MIN_H as i32, (POPUP_MAX_H as i32).min(ch));
    let left = whole_f(placement.anchor.x, 0, cw);
    let right = whole_f(placement.anchor.x + placement.anchor.width, left, cw);
    let anchor_bottom = whole_f(placement.anchor.y + placement.anchor.height, 0, ch);
    let floor = anchor_bottom.max(placement.page_top.map_or(0, |t| whole_f(t, 0, ch)));
    let y = whole_f(placement.top, floor, ch).min(ch - height).max(floor);
    let preferred_x = if placement.rtl { left } else { right - width };
    let x = whole_i(preferred_x, 0, (cw - width).max(0));
    let clipped_h = height.min((ch - y).max(0)).max(0);
    PopupRect { x, y, width: width.max(0) as u32, height: clipped_h as u32 }
}

fn whole_f(value: f32, low: i32, high: i32) -> i32 {
    whole_i(if value.is_finite() { value.round() as i32 } else { low }, low, high)
}

fn whole_i(value: i32, low: i32, high: i32) -> i32 {
    value.clamp(low, high.max(low))
}

/// Explicit state machine for the one-at-a-time anchored extension popup.
#[derive(Clone, Debug, Default)]
pub enum PopupState {
    #[default]
    Closed,
    AwaitingUrl {
        ext_id: String,
        placement: PopupPlacement,
        about_tab: Option<u64>,
    },
    Open {
        ext_id: String,
        tab_id: u64,
        url: String,
        placement: PopupPlacement,
        size: (u32, u32),
        about_tab: Option<u64>,
        surface: TabSurface,
    },
}

/// Explicit focus handoff state machine for the anchored extension popup.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum PopupFocus {
    #[default]
    Idle,
    /// Popup opened; `poll_popup_focus` still needs to focus `"browser-ext-popup"`.
    Opening { focused: bool },
    /// Popup currently holds Rune keyboard focus.
    Focused,
    /// Focused popup dismissed; `poll_popup_focus` restores focus to `"browser-surface"`.
    RefocusPage,
}

impl PopupFocus {
    pub(crate) fn is_focused(self) -> bool {
        matches!(self, Self::Opening { focused: true } | Self::Focused)
    }
}

/// View of a currently open extension popup for desktop rendering.
pub struct OpenExtensionPopup<'a> {
    pub ext_id: &'a str,
    pub tab_id: u64,
    pub placement: PopupPlacement,
    pub size: (u32, u32),
    pub about_tab: Option<u64>,
}

impl BrowserHost {
    /// User clicked extension `ext_id` in the toolbar puzzle menu (`popup.ts:75`).
    pub fn click_extension(&mut self, ext_id: &str, placement: PopupPlacement, about_tab: Option<u64>) {
        if !self.engine_extensions() {
            return;
        }
        if matches!(&self.extensions.popup, PopupState::Open { ext_id: open_id, .. } if open_id == ext_id) {
            self.close_extension_popup();
            return;
        }
        self.close_extension_popup();
        self.extensions.popup = PopupState::AwaitingUrl {
            ext_id: ext_id.to_owned(),
            placement,
            about_tab,
        };
        self.send(HostMsg::ClickExtension { ext_id: ext_id.to_owned() });
    }

    /// Closes any open anchored extension popup and releases its OSR browser & surface.
    pub fn close_extension_popup(&mut self) -> bool {
        self.close_extension_popup_inner(true, true)
    }

    /// Closes any open anchored extension popup without emitting `HostMsg::FocusTab` (used on
    /// OS window blur so a blurred window cannot steal engine focus from an auxiliary window's
    /// embedded surface, or when the caller immediately issues `focus_tab`).
    pub fn close_extension_popup_without_engine_focus(&mut self) -> bool {
        self.close_extension_popup_inner(true, false)
    }

    pub(crate) fn close_extension_popup_inner(&mut self, refocus_page: bool, focus_engine: bool) -> bool {
        let was_focused = self.extensions.popup_focus.is_focused();
        if matches!(self.extensions.popup_focus, PopupFocus::Opening { .. } | PopupFocus::Focused) {
            self.extensions.popup_focus = PopupFocus::Idle;
        }
        match std::mem::replace(&mut self.extensions.popup, PopupState::Closed) {
            PopupState::Closed => false,
            PopupState::AwaitingUrl { .. } => true,
            PopupState::Open { tab_id, about_tab, surface, .. } => {
                self.extensions.popup_focus = if refocus_page && was_focused {
                    PopupFocus::RefocusPage
                } else {
                    PopupFocus::Idle
                };
                self.clear_tab_ime(tab_id);
                surface.clear();
                self.surfaces.lock().unwrap_or_else(PoisonError::into_inner).remove(&tab_id);
                crate::client::release_claimed_tab_id(tab_id);
                self.send(HostMsg::CloseTab { tab_id });
                if focus_engine && was_focused && let Some(owner) = about_tab.or(self.focused_tab) {
                    self.restore_active_tab_focus(owner);
                }
                true
            }
        }
    }

    /// Re-sends `HostMsg::FocusTab` for `tab_id` when it is still the active, mounted engine tab
    /// and no other surface (such as a plugin `ui.embed`) holds keyboard focus.
    pub fn restore_active_tab_focus(&self, tab_id: u64) {
        if self.focused_tab != Some(tab_id) || !self.tabs.iter().any(|t| t.id == tab_id && t.has_engine_tab) {
            return;
        }
        let mounted = if self.caps.tab_lifecycle() {
            self.visible_tabs.contains(&tab_id)
        } else {
            self.visible_tabs.is_empty() || self.visible_tabs.contains(&tab_id)
        };
        if mounted && !self.has_focused_other_surface("browser-surface") {
            self.send(HostMsg::FocusTab { tab_id });
        }
    }

    /// Closes any open anchored extension popup if its backing tab matches `tab_id`.
    pub(crate) fn close_popup_if_tab(&mut self, tab_id: u64) -> bool {
        if self.popup_tab_id() == Some(tab_id) {
            return self.close_extension_popup();
        }
        false
    }

    pub fn popup_tab_id(&self) -> Option<u64> {
        match &self.extensions.popup {
            PopupState::Open { tab_id, .. } => Some(*tab_id),
            _ => None,
        }
    }

    pub fn popup_focused(&self) -> bool {
        self.extensions.popup_focus.is_focused() && self.popup_tab_id().is_some()
    }

    pub fn set_popup_focused(&mut self, focused: bool) {
        if !focused {
            self.clear_suppressed_keys();
        }
        if self.popup_tab_id().is_none() {
            if matches!(self.extensions.popup_focus, PopupFocus::Opening { .. } | PopupFocus::Focused) {
                self.extensions.popup_focus = PopupFocus::Idle;
            }
            return;
        }
        self.extensions.popup_focus = match (self.extensions.popup_focus, focused) {
            (PopupFocus::Opening { .. }, f) => PopupFocus::Opening { focused: f },
            (_, true) => PopupFocus::Focused,
            (_, false) => PopupFocus::Idle,
        };
    }

    pub fn popup_needs_focus(&self) -> bool {
        matches!(self.extensions.popup_focus, PopupFocus::Opening { .. })
    }

    pub fn popup_refocus_page(&self) -> bool {
        matches!(self.extensions.popup_focus, PopupFocus::RefocusPage)
    }

    pub fn take_popup_needs_focus(&mut self) -> bool {
        if let PopupFocus::Opening { focused } = self.extensions.popup_focus {
            let open = self.popup_tab_id().is_some();
            self.extensions.popup_focus = if focused && open { PopupFocus::Focused } else { PopupFocus::Idle };
            open
        } else {
            false
        }
    }

    pub fn take_popup_refocus_page(&mut self) -> bool {
        if matches!(self.extensions.popup_focus, PopupFocus::RefocusPage) {
            self.extensions.popup_focus = PopupFocus::Idle;
            self.popup_tab_id().is_none()
        } else {
            false
        }
    }

    /// Records the latest finite positive browser pane size, returning `true` when it changed.
    pub fn set_pane_size(&self, width: f32, height: f32) -> bool {
        if !width.is_finite() || !height.is_finite() || width <= 0.0 || height <= 0.0 {
            return false;
        }
        if self.extensions.pane_size.get().is_some_and(|(pw, ph)| {
            pw.to_bits() == width.to_bits() && ph.to_bits() == height.to_bits()
        }) {
            return false;
        }
        self.extensions.pane_size.set(Some((width, height)));
        true
    }

    /// Records the latest finite positive host window size via interior mutability.
    /// Returns `true` without overwriting the stored size when a `>= 1 pt` change must close an
    /// open extension popup (`popup.ts:55`), so callers can follow up with
    /// [`Self::observe_window_size`] under `&mut self` and skip `&mut self` otherwise.
    pub fn record_window_size(&self, width: f32, height: f32) -> bool {
        if !width.is_finite() || !height.is_finite() || width <= 0.0 || height <= 0.0 {
            return false;
        }
        let prev = self.extensions.window_size.get();
        if prev.is_some_and(|(pw, ph)| {
            pw.to_bits() == width.to_bits() && ph.to_bits() == height.to_bits()
        }) {
            return false;
        }
        if let Some((pw, ph)) = prev
            && ((pw - width).abs() >= 1.0 || (ph - height).abs() >= 1.0)
            && self.popup_tab_id().is_some()
        {
            return true;
        }
        self.extensions.window_size.set(Some((width, height)));
        false
    }

    /// Closes any open extension popup when the host window resizes (`popup.ts:55`).
    pub fn observe_window_size(&mut self, width: f32, height: f32) -> bool {
        if !self.record_window_size(width, height) {
            return false;
        }
        self.extensions.window_size.set(Some((width, height)));
        self.close_extension_popup()
    }

    /// Active anchored extension popup for layout/rendering, if one is open.
    pub fn extension_popup(&self) -> Option<OpenExtensionPopup<'_>> {
        match &self.extensions.popup {
            PopupState::Open { ext_id, tab_id, placement, size, about_tab, .. } => Some(OpenExtensionPopup {
                ext_id,
                tab_id: *tab_id,
                placement: *placement,
                size: *size,
                about_tab: *about_tab,
            }),
            _ => None,
        }
    }

    pub(crate) fn popup_layout_size(&self) -> Option<(u64, f32, f32)> {
        let PopupState::Open { tab_id, size, placement, .. } = &self.extensions.popup else {
            return None;
        };
        let (w_pt, h_pt) = if let Some((pw, ph)) = self.extensions.pane_size.get() {
            let content = ((pw - 16.0).max(POPUP_MIN_W as f32), (ph - 12.0).max(POPUP_MIN_H as f32));
            let rect = popup_bounds(*placement, *size, content);
            (rect.width.max(POPUP_MIN_W) as f32, rect.height.max(POPUP_MIN_H) as f32)
        } else {
            (size.0 as f32, size.1 as f32)
        };
        Some((*tab_id, w_pt, h_pt))
    }

    /// Renders the open anchored extension popup's OSR surface (`[25..800]×[25..600]`) with
    /// pointer, wheel, and keyboard forwarding (Escape dismisses the popup).
    #[inline]
    pub fn popup_surface_el<S: 'static>(
        &self,
        key: impl Into<String>,
        surface_id: u64,
        scale: f32,
        view_zoom: f32,
        access: fn(&mut S) -> &mut BrowserHost,
    ) -> Option<El> {
        if !matches!(self.extensions.popup, PopupState::Open { .. }) {
            return None;
        }
        self.popup_surface_el_inner(key.into(), surface_id, scale, view_zoom, access)
    }

    fn popup_surface_el_inner<S: 'static>(
        &self,
        key: String,
        surface_id: u64,
        scale: f32,
        view_zoom: f32,
        access: fn(&mut S) -> &mut BrowserHost,
    ) -> Option<El> {
        let PopupState::Open { surface, .. } = &self.extensions.popup else {
            return None;
        };
        let (tab_id, w_pt, h_pt) = self.popup_layout_size()?;
        let (z, slot) = (view_zoom.max(0.01), DragSlot::Popup(surface_id));
        self.retarget_surface_drag(slot, tab_id);
        let node = el()
            .key(key)
            .w(w_pt)
            .h(h_pt)
            .focusable(true)
            .pointer_buttons([PointerButton::Middle, PointerButton::Secondary]);
        Some(
            wire_osr_pointer_and_keys(node, surface, surface_id, tab_id, z, access, OsrTarget::Popup)
                .on_focus_change(move |s: &mut S, focused: bool, _tx| {
                    access(s).set_popup_focused(focused);
                })
                .on_unmount(move |s: &mut S, tx| {
                    access(s).release_surface_drag(slot);
                    tx.live_only();
                })
                .on_layout_tx(move |s: &mut S, [_, _, w, h], tx| {
                    let width_pt = (w * z).max(POPUP_MIN_W as f32);
                    let height_pt = (h * z).max(POPUP_MIN_H as f32);
                    access(s).send(HostMsg::Resize { tab_id, width_pt, height_pt, scale: scale.max(1.0) });
                    tx.live_only();
                })
                .on_magnify(|_: &mut S, _: rune::MagnifyEvent, tx: &mut rune::Tx| {
                    tx.live_only();
                    true
                }),
        )
    }

    pub(super) fn open_requested_popup(&mut self, ext_id: String, url: String) -> bool {
        // Only allow opening a page of `ext_id`'s own `chrome-extension://<ext_id>/` origin.
        if !url.starts_with(&format!("chrome-extension://{ext_id}/")) {
            self.close_extension_popup();
            return true;
        }
        let (placement, about_tab) = match &self.extensions.popup {
            PopupState::AwaitingUrl { ext_id: wanted, placement, about_tab } if wanted == &ext_id => {
                (*placement, *about_tab)
            }
            _ => (PopupPlacement::default(), self.focused_tab_id()),
        };
        self.close_extension_popup_inner(false, false);
        let (tab_id, surface) = self.alloc_tab_surface(TabSurface::new());
        let scale = self.last_viewport.1.max(1.0);
        let init_size = (320u32, 420u32);
        self.extensions.popup = PopupState::Open {
            ext_id,
            tab_id,
            url: url.clone(),
            placement,
            size: init_size,
            about_tab,
            surface,
        };
        self.extensions.popup_focus = PopupFocus::Opening { focused: true };
        let fps = self.display_fps.load(std::sync::atomic::Ordering::Relaxed);
        if fps != 0 {
            self.send(HostMsg::SetFrameRate { tab_id: Some(tab_id), fps });
        }
        self.send(HostMsg::OpenTab {
            tab_id,
            url,
            width_pt: init_size.0 as f32,
            height_pt: init_size.1 as f32,
            scale,
            focused: true,
            file_roots: Vec::new(),
            context: ContextKind::Default,
            preview: None,
            agent_driven: false,
            allow_extension_pages: true,
            is_popup: true,
            ext_open_request_id: None,
        });
        true
    }

    pub(super) fn resize_popup(&mut self, ext_id: &str, width: u32, height: u32) -> bool {
        let (w, h) = (width.clamp(POPUP_MIN_W, POPUP_MAX_W), height.clamp(POPUP_MIN_H, POPUP_MAX_H));
        let mut resized_tab = None;
        if let PopupState::Open { ext_id: open_id, tab_id, size, .. } = &mut self.extensions.popup
            && open_id == ext_id
            && *size != (w, h)
        {
            *size = (w, h);
            resized_tab = Some(*tab_id);
        }
        if let Some(tab_id) = resized_tab {
            let scale = self.last_viewport.1.max(1.0);
            self.send(HostMsg::Resize { tab_id, width_pt: w as f32, height_pt: h as f32, scale });
            return true;
        }
        false
    }
}