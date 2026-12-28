//! Mobile safe-area, keyboard-inset, and edge-to-edge panel bleed geometry for `super::shell`.
//!
//! Official references:
//! - `packages/app/src/runtime/platform/keyboard.ts:17-24` (detects visual vs. layout viewport
//!   height difference for overlay vs. viewport-resizing soft keyboards; `view::app` zeroes
//!   `safe[2]` while the keyboard resizes the layout viewport)
//! - `packages/app/src/shell/shell.tsx:309-311,389-401` (mobile shell bleed and panel margins)
//! - `packages/app/src/shell/titlebar/titlebar.tsx:208,220,795` (bottom mobile titlebar height
//!   `calc(28px + max(8px, safe_area_bottom))`)
//! - `packages/app/src/composer/editor/editor.tsx:1849-1855,1890` (touch action bar clearance)
//!
//! Deliberate improvement over official: when `touch_bar` is hidden on a session conversation,
//! official stacks `34px` safe area + `12px` dock padding + `1px` `#root` padding (`47px` dead
//! space below the unfocused composer or `"Session location unavailable"` card). Because
//! `composer-dock` already adds `DOCK_SIDE` (`12 pt`) of bottom padding, we clamp the total
//! physical bottom clearance below the card to `HOME_INDICATOR_CLEAR` (`21 pt`: symmetric `8 pt`
//! below / `5 pt` home indicator pill / `8 pt` above pill — identical to Apple's `21 pt`
//! landscape safe area, clearing even iPhone 15/16 Pro's `R = 55 pt` display corner by `6.59 pt`
//! for a `12 pt`-inset card with `10 pt` bottom corners), divided by `zoom` so physical clearance
//! stays `>= 21 pt` at every zoom level. Edge-to-edge routes without `composer-dock` (`Home`,
//! `Terminal`, `Files`, `Changes`, `Settings`, `Automations`, `Draft`, session error panels, or
//! the debug status bar) keep the full `bar_inset_b` (`34 pt`) protection.

use super::chrome::WindowChrome;
use crate::{App, Route};

/// Physical bottom clearance (in unzoomed points) for a bottom-docked composer/card above the iOS
/// home indicator (`y = 8..13 pt`).
const HOME_INDICATOR_CLEAR: f32 = 21.0;

/// Minimum shell height outside vertical window chrome (in zoomed points) preserved when a native
/// desktop overlay `keyboard_inset` (Windows `IFrameworkInputPane`) is active: keeps the 48 pt
/// session header, single-line composer dock (~102 pt), timeline breathing room, 8 pt panel margin,
/// and sidebar navigation actions (~147 pt) from collapsing or overlapping on short/zoomed windows.
const MIN_DESKTOP_KB_CONTENT_H: f32 = 240.0;

/// Clamps a native desktop overlay `keyboard_inset` (in zoomed points) so `window-column` bottom
/// clearance cannot crush `window-body` below `chrome_vertical + MIN_DESKTOP_KB_CONTENT_H`.
fn clamp_desktop_keyboard_inset(kb: f32, window_h: f32, chrome_vertical: f32) -> f32 {
    if !kb.is_finite() || kb <= 0.0 || !window_h.is_finite() || window_h <= 0.0 {
        return 0.0;
    }
    let chrome_v = if chrome_vertical.is_finite() && chrome_vertical > 0.0 {
        chrome_vertical
    } else {
        0.0
    };
    kb.min((window_h - (chrome_v + MIN_DESKTOP_KB_CONTENT_H)).max(0.0))
}

/// Returns `window-column` bottom clearance (`foot_clear`), clamping on native desktop only while
/// `kb > 0.0` so steady-state frames keep zero height subscription and the global
/// `opencode_ui::style::keyboard_inset()` stays exact for dialogs and popovers.
pub(super) fn shell_foot_clear(
    foot_clear: f32,
    kb: f32,
    chrome: WindowChrome,
    cx: &rune::Cx<App>,
) -> f32 {
    if cfg!(target_arch = "wasm32")
        || !kb.is_finite()
        || kb <= 0.0
        || !foot_clear.is_finite()
        || foot_clear <= 0.0
    {
        return foot_clear;
    }
    let win_h = cx
        .layout_with("zoom", |r| r[3])
        .filter(|&h| h.is_finite() && h > 0.0)
        .unwrap_or_else(|| cx.window_size().1);
    clamp_desktop_keyboard_inset(foot_clear, win_h, chrome.top() + chrome.foot())
}

/// Safe-area and keyboard insets resolved before `composer::touch::bar` is built.
#[derive(Clone, Copy)]
pub(super) struct Insets {
    pub inset_l: f32,
    pub inset_r: f32,
    pub inset_b: f32,
    pub bar_inset_b: f32,
    kb_clear: f32,
    phone_bleed: bool,
    zoom: f32,
}

/// Panel margins, padding, footer clearance, and web root pad derived from `Insets` once
/// `touch_bar` presence is known.
#[derive(Clone, Copy)]
pub(super) struct ShellBleed {
    pub narrow_bleed_x: bool,
    pub panel_inset_x: f32,
    pub panel_mb: f32,
    pub panel_pb: f32,
    pub foot_clear: f32,
    pub web_pad: f32,
}

impl Insets {
    /// Resolves bleeding side/bottom insets and keyboard clearance for the current frame.
    pub(super) fn new(safe: [f32; 4], raw_safe: [f32; 4], bleed: bool, kb: f32, zoom: f32) -> Self {
        let [_, inset_r, inset_b, inset_l] = if bleed { safe } else { [0.0; 4] };
        let bar_inset_b = (inset_b - kb).max(0.0);
        let kb_clear = (kb - (safe[2] - inset_b)).max(0.0);
        // Derive horizontal phone bleed strictly from raw device safe-area insets (independent of
        // `kb_resizes` and `touch_bar`) so opening/closing the keyboard or tapping the composer
        // never shifts timeline width by 4 pt or remounts `panel-frame`.
        let phone_bleed = bleed && (raw_safe[0] + raw_safe[1] + raw_safe[2] + raw_safe[3] > 0.0);
        Self {
            inset_l,
            inset_r,
            inset_b,
            bar_inset_b,
            kb_clear,
            phone_bleed,
            zoom: zoom.max(super::EFFECTIVE_ZOOM_MIN),
        }
    }

    /// Computes panel bleed, margins, composer-foot residual padding, and `foot_clear`.
    pub(super) fn layout(
        self,
        s: &App,
        inset: f32,
        touch_bar: bool,
        bottom_slot_visible: bool,
        chrome: WindowChrome,
    ) -> ShellBleed {
        let narrow_bleed_x =
            chrome.narrow && !bottom_slot_visible && !chrome.bottom && self.phone_bleed;
        let panel_bleed_bottom = narrow_bleed_x && !touch_bar;
        let session_composer_foot = panel_bleed_bottom
            && !s.settings_open()
            && !*s.diag.debug
            && matches!(
                &*s.route,
                Route::Session { id, .. }
                    if s.narrow_view() == crate::narrow::machine::CONVERSATION
                        && crate::session_state::view(s, id) == crate::session_state::View::Session
            );
        let panel_inset_x = if narrow_bleed_x { 0.0 } else { inset };
        let panel_mb = if narrow_bleed_x {
            0.0
        } else if chrome.bottom {
            8.0 + chrome.foot()
        } else if chrome.narrow {
            (8.0 - self.bar_inset_b).max(0.0)
        } else {
            0.0
        };
        let panel_pb = if !panel_bleed_bottom {
            0.0
        } else if session_composer_foot {
            let home_clear = HOME_INDICATOR_CLEAR / self.zoom;
            (self.bar_inset_b.min(home_clear) - super::DOCK_SIDE).max(0.0)
        } else {
            self.bar_inset_b
        };
        let foot_clear = if touch_bar || panel_bleed_bottom {
            self.kb_clear
        } else if chrome.bottom {
            // `titlebar.rs` already keeps 8 pt below its 28 pt controls; subtract 8 from the raw
            // bottom inset (not `bar_inset_b`, which already subtracted `kb`) so partial keyboard
            // overlap never dips below `titlebar.tsx:208` (`calc(28px + max(8px, safe_area_bottom))`).
            (self.inset_b - 8.0).max(0.0).max(self.kb_clear)
        } else {
            self.inset_b.max(self.kb_clear)
        };
        let web_pad = if narrow_bleed_x { 0.0 } else { 1.0 };
        ShellBleed {
            narrow_bleed_x,
            panel_inset_x,
            panel_mb,
            panel_pb,
            foot_clear,
            web_pad,
        }
    }
}
