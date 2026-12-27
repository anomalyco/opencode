//! Object-safe host boundary and pure-data DTO for the session-tab hover preview card.
//!
//! All state transitions, hover/scroll gating, card resolution, and native floating popup
//! lifecycle helpers operate on `&dyn TabPreviewHost` / `&mut dyn TabPreviewHost`. Only the render
//! entrypoint (`preview::view`) takes a thin `H: TabPreviewHost + 'static` bound to read
//! `rune::Cx<H>` layout and scale.

#![forbid(unsafe_code)]

use rune::Tx;
#[cfg(not(target_arch = "wasm32"))]
use rune::{Direction, WindowHandle};

#[cfg(not(target_arch = "wasm32"))]
use super::floating::TabPreviewPopup;
use super::preview::Preview;

/// Pure-data fields fetched from the host for a single session tab's hover preview card.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TabCard {
    /// Project name, or folder/scratch fallback label.
    pub project: String,
    /// Full session title.
    pub title: String,
    /// Display path (tilde-shortened, before zero-width break insertion).
    pub path: String,
    /// Server label when multiple servers are listed and the tab is not on the built-in server.
    pub server: Option<String>,
}

/// Object-safe per-window host boundary for the session-tab hover preview.
pub trait TabPreviewHost {
    /// Tracked read of the window's preview state (subscribes the active view region).
    fn preview(&self) -> &Preview;

    /// Untracked read of the window's preview state (never subscribes or bumps reactive version).
    fn preview_untracked(&self) -> &Preview;

    /// Whether this window allows hover previews to start or remain pending (never subscribes).
    fn allows_preview_untracked(&self) -> bool;

    /// Tracked mutable write of the window's preview state (called only on real `Open`/`Closed`
    /// or `Warm` expiry transitions).
    fn preview_mut(&mut self) -> &mut Preview;

    /// Cancels any pending hover prefetch when wheel scrolling starts over a tab strip.
    fn clear_hover_prefetch(&self, tx: &mut Tx);

    /// Whether tab `id` is a draft tab without a backing session.
    fn is_draft_tab(&self, id: &str) -> bool;

    /// Whether tab `id`'s preview card is currently blocked by a drag, section edit/selection,
    /// multi-selection, rename, or open context menu (tracked reads).
    fn preview_blocked(&self, id: &str) -> bool;

    /// Whether tab `id`'s context menu is currently open, read without subscribing.
    fn tab_menu_open_untracked(&self, id: &str) -> bool;

    /// Whether the window is currently in the narrow layout (`tab-popover.tsx:61`).
    fn is_narrow(&self) -> bool;

    /// Whether the active tab layout renders tabs in a vertical sidebar.
    fn layout_has_sidebar(&self) -> bool;

    /// Returns the card fields for session tab `id`, or `None` when the tab has no session.
    fn tab_card(&self, id: &str) -> Option<TabCard>;

    /// Untracked read of the window's native floating popup slot, if registered.
    #[cfg(not(target_arch = "wasm32"))]
    fn try_popup_untracked(&self) -> Option<&TabPreviewPopup>;

    /// Whether the window permits hosting the hover card as a native floating popup.
    #[cfg(not(target_arch = "wasm32"))]
    fn wants_native_popup(&self) -> bool;

    /// Returns this window's native handle if open (reads window id without subscribing).
    #[cfg(not(target_arch = "wasm32"))]
    fn window_handle(&self) -> Option<WindowHandle>;

    /// Effective interface zoom composed with OS accessibility `system_text_scale`.
    #[cfg(not(target_arch = "wasm32"))]
    fn effective_zoom_for(&self, system_text_scale: f32) -> f32;

    /// Current layout direction (`Ltr` or `Rtl`) for measuring and placing the floating card.
    #[cfg(not(target_arch = "wasm32"))]
    fn ui_direction(&self) -> Direction;
}
