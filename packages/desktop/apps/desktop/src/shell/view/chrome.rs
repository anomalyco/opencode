//! Where the window's own controls sit over the shell (`Cx::chrome_insets`), per tab layout
//! (`titlebar.tsx`, `shell.tsx`). Top tabs keep a titlebar row everywhere: Desktop's 44pt on
//! Windows with the caption buttons at its end, 36pt elsewhere with the traffic lights at its
//! start. Side tabs and the inbox keep the row on Windows only, with the sidebar toggle in it;
//! elsewhere the traffic lights share the sidebar's header line. Below a Windows row the shell
//! sits 1pt down, elsewhere 8pt.
//!
//! Linux takes Windows' row where the window has no frame but Rune's (a Wayland compositor that
//! draws none, GNOME's: `Cx::chrome_insets` then has a height): the window's controls sit in the
//! row, in place of a second bar above it. Desktop itself keeps the system's frame on Linux, so
//! this row is ours alone (#1146). Under X11 and compositors that draw the frame, Linux is as
//! before.

use std::cell::Cell;

use rune::{ChromeInsets, Color, Titlebar};

use crate::layout_state::TabLayout;

/// The titlebar the window declares at launch (`App::titlebar`): Desktop's 44pt on Windows
/// (`defaults.ts`'s `titlebarHeight`) and on Linux, where it is the row Rune's own frame puts the
/// window's controls in and nothing under a native frame; the session header's 48pt line on macOS.
pub(crate) const TITLEBAR_H: f32 = if cfg!(any(target_os = "windows", target_os = "linux")) { 44.0 } else { 48.0 };

/// Windows keeps a titlebar row of its own above the sidebar and panels in every layout.
const WINDOWS: bool = cfg!(target_os = "windows");

/// Top tabs' row off Windows (`titlebarHeight`): 36pt, its 28pt controls 8pt down.
const TOP_ROW_H: f32 = 36.0;
const TOP_ROW_PAD: f32 = 8.0;

/// The shell's inset above the sidebar and panels (`--shell-top-inset`).
const TOP_INSET: f32 = 8.0;
/// Below a Windows row, Desktop keeps only the panels' outline clear.
const TOP_INSET_UNDER_ROW: f32 = 1.0;

/// The window's chrome as this frame's view sees it: plain data read once per frame.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct WindowChrome {
    /// Physical left inset reserved for the window's own controls (`ChromeInsets::leading`):
    /// macOS LTR traffic lights, mirrored Windows RTL caption buttons, or Linux left-edge buttons.
    /// 0 without controls on the physical left edge.
    pub lights_end: f32,
    /// The titlebar row's height; 0 where the shell has none.
    pub row_h: f32,
    /// Points above the row's controls: 8 in a 36pt row, 0 in Windows' 44pt one.
    pub row_pad: f32,
    /// Physical right inset reserved for the window's own controls (`ChromeInsets::trailing`):
    /// Windows LTR caption buttons, mirrored macOS RTL traffic lights, or Linux right-edge buttons.
    /// 0 without controls on the physical right edge.
    pub caption_w: f32,
    /// One device pixel in shell points, as Chromium draws a 1px CSS rule at this scale and zoom.
    pub hairline: f32,
    /// The layout the shell shows: top tabs' while the window is narrow.
    pub layout: TabLayout,
    /// The window is below Desktop's 768 px breakpoint (`narrow`).
    pub narrow: bool,
    /// A narrow window keeps its titlebar row along its foot (Settings › Bottom navigation).
    pub bottom: bool,
    /// The window's own controls sit in a titlebar row every layout keeps: Windows, and Linux
    /// where the window's frame is Rune's.
    pub caption_row: bool,
    /// Measured height of the global `window.top` plugin strip mounted directly below the titlebar row.
    pub top_slot_h: f32,
}

thread_local! {
    static CHROME: Cell<WindowChrome> = const {
        Cell::new(WindowChrome { lights_end: 0.0, row_h: 0.0, row_pad: 0.0, caption_w: 0.0, hairline: 1.0, layout: TabLayout::Horizontal, narrow: false, bottom: false, caption_row: WINDOWS, top_slot_h: 0.0 })
    };
}

/// Tighter Windows titlebar row when no horizontal tabs sit in it (side tabs / inbox): 36pt
/// (+ 1pt inset = 37pt, keeping 4pt above and 5pt below untouched 28pt controls). Top tabs stay
/// at 44pt to match macOS's 44pt (8 + 28 + 8) rather than going tighter than macOS.
const WINDOWS_SIDE_TITLEBAR_H: f32 = 36.0;

/// The titlebar's height in window points at the app's `zoom`, for `Cx::titlebar_height`.
/// Grows with a zoom in and holds zoomed out, as Windows caption buttons do (`titleBarOverlay`).
pub(crate) fn titlebar_height(zoom: f32) -> f32 {
    TITLEBAR_H * zoom.max(1.0)
}

/// The main window's Windows/Linux titlebar height for `layout` at `zoom`.
pub(crate) fn layout_titlebar_height(layout: TabLayout, zoom: f32) -> f32 {
    let base = if WINDOWS && layout == TabLayout::Vertical { WINDOWS_SIDE_TITLEBAR_H } else { TITLEBAR_H };
    base * zoom.max(1.0)
}

/// The titlebar macOS declares for `layout` at `zoom` (`titlebar.tsx`): top tabs' 36pt band
/// with the traffic lights at its start, 14pt in and centred on its controls; at the window's
/// top edge, `(14, 14)`, while a narrow window keeps the row along its foot (`bottom`); or the
/// sidebar header's 48pt line, the buttons centred 27pt in and 32pt down at every zoom, as the
/// sidebar's icons are (`macVerticalTrafficLights`).
pub(crate) fn mac_titlebar(layout: TabLayout, zoom: f32, bottom: bool) -> Titlebar {
    match layout {
        TabLayout::Horizontal if bottom => Titlebar::new((TOP_ROW_H * zoom).round()).traffic_lights(14.0, 14.0),
        TabLayout::Horizontal => Titlebar::new((TOP_ROW_H * zoom).round()).traffic_lights(14.0, (22.0 * zoom - 7.0).round()),
        TabLayout::Vertical => Titlebar::new(TITLEBAR_H).traffic_lights((27.0 * zoom - 7.0).round(), (32.0 * zoom - 7.0).round()),
    }
}

/// The titlebar macOS declares for the dedicated popped-out Settings window (`shell.tsx`,
/// `opencode#67759`): 42 pt band with traffic lights at `(14, 14)`.
pub(crate) fn settings_mac_titlebar() -> Titlebar {
    Titlebar::new(42.0).traffic_lights(14.0, 14.0)
}

/// The titlebar `view::app`'s first run sets in a window of the saved layout and zoom
/// (`App::load_live`, `App::new_window`), for `rune::App::titlebar`: the window opens with its
/// traffic lights there, so Rune draws a launch's first frame once. With `App::chrome`'s spot
/// (side tabs' at 100 %) top tabs' first frame was drawn, the lights moved, and the frame drawn
/// again before it reached the screen. Where this differs from the view's (a narrow window with
/// side tabs, whose first frame has top tabs' row) Rune still draws twice.
#[cfg(target_os = "macos")]
pub(crate) fn saved_mac_titlebar() -> Titlebar {
    let settings = crate::appearance::load_cached_settings();
    let layout = crate::arg("--tab-layout").map_or_else(|| settings.effective_tab_layout(), |layout| TabLayout::parse(Some(&layout)));
    let zoom = crate::tabs::load_zoom().or_else(|| crate::arg("--zoom").and_then(|z| z.parse::<f32>().ok())).unwrap_or(1.0);
    let eff = super::active_zoom(zoom.clamp(crate::shortcuts::ZOOM_MIN, crate::shortcuts::ZOOM_MAX));
    mac_titlebar(layout, eff, false)
}

/// Notes the window's chrome for this frame's view (`view::app`), drawn at the app's `zoom`.
/// The insets and `scale` are the view's (`Cx::chrome_insets`, `Cx::env`), at the zoom. On Windows the row
/// is the titlebar's height (`titlebar_height`), so it lines up with the caption buttons at
/// every zoom: 44pt zoomed out (`44 / min(zoom, 1)` in the shell, as Desktop's), and 44 shell
/// points zoomed in.
/// `notch`: the browser reports a top safe area (a phone's status bar or camera housing).
pub(crate) fn set_chrome(insets: ChromeInsets, zoom: f32, scale: f32, layout: TabLayout, narrow: bool, bottom: bool, notch: bool, reserve_row: bool) {
    // Rune's own frame on Linux reports the titlebar's height, as Windows' does; a native frame
    // reports none.
    let caption_row = WINDOWS || (cfg!(target_os = "linux") && insets.height > 0.0);
    let (row_h, row_pad) = match () {
        // Full screen hides the caption buttons, not the row.
        _ if caption_row => (layout_titlebar_height(layout, zoom) / zoom, 0.0),
        // A narrow page's top row keeps 16 under a top safe area, 8 without one (`titlebar.tsx`'s
        // `mobileTopClearance`: `max(8px, min(16px, env(safe-area-inset-top) * 1000))`).
        _ if layout == TabLayout::Horizontal && narrow && !bottom && notch => (TOP_ROW_H + 8.0, TOP_ROW_PAD + 8.0),
        _ if layout == TabLayout::Horizontal => (TOP_ROW_H, TOP_ROW_PAD),
        _ if reserve_row => (TOP_ROW_H, TOP_ROW_PAD),
        _ => (0.0, 0.0),
    };
    let hairline = scale.floor().max(1.0) / scale;
    // Linux's controls are in the row, so it stays at the window's top: along the foot they
    // would sit over the panels with nothing to move the window by.
    let bottom = narrow && bottom && (WINDOWS || !caption_row);
    let chrome = WindowChrome { lights_end: insets.leading, row_h, row_pad, caption_w: insets.trailing, hairline, layout, narrow, bottom, caption_row, top_slot_h: 0.0 };
    CHROME.with(|c| c.set(chrome));
    // Keep modal dialogs clear of Windows' visible custom-frame caption buttons (which hit-test
    // `HTCLOSE` ahead of raised client overlays, including mirrored RTL caption buttons on the
    // physical left edge); macOS, Linux, Web, mobile, and hidden-caption Windows fullscreen stay 0.
    let dialog_top =
        if cfg!(target_os = "windows") && (chrome.lights_end > 0.0 || chrome.caption_w > 0.0) {
            chrome.row_h.max(insets.height)
        } else {
            0.0
        };
    opencode_ui::style::set_dialog_top_inset(dialog_top);
}

impl std::hash::Hash for WindowChrome {
    fn hash<H: std::hash::Hasher>(&self, state: &mut H) {
        [
            self.lights_end.to_bits(),
            self.row_h.to_bits(),
            self.row_pad.to_bits(),
            self.caption_w.to_bits(),
            self.hairline.to_bits(),
            self.top_slot_h.to_bits(),
        ]
        .hash(state);
        self.layout.hash(state);
        [self.narrow, self.bottom, self.caption_row].hash(state);
    }
}

/// The window's chrome for the view being built.
pub(crate) fn chrome() -> WindowChrome {
    CHROME.with(Cell::get)
}

/// Replaces the thread-local window chrome and returns the previous value so isolated
/// `RetainedRegion` splices keep multi-window chrome state isolated.
pub(crate) fn replace_chrome(next: WindowChrome) -> WindowChrome {
    CHROME.with(|c| c.replace(next))
}

pub(crate) fn set_top_slot_h(h: f32) {
    CHROME.with(|c| {
        let mut next = c.get();
        next.top_slot_h = if h.is_finite() && h > 0.0 { h } else { 0.0 };
        c.set(next);
    });
}

impl WindowChrome {
    /// Physical left and right insets reserved for the window's own controls (`ChromeInsets::leading`
    /// and `ChromeInsets::trailing`): macOS traffic lights, Windows caption buttons (including
    /// mirrored RTL caption buttons on the physical left edge), or Linux frame buttons. Pair with
    /// `.unmirrored()` so physical pin edges always clear the native controls.
    pub fn physical_chrome_insets(&self) -> (f32, f32) {
        (self.lights_end, self.caption_w)
    }

    /// Where the sidebar and panels start: under the titlebar row, or the shell's inset.
    pub fn top(&self) -> f32 {
        self.chrome_top() + self.top_slot_h
    }

    /// Top inset reserved solely by the titlebar row (excluding `window.top`).
    pub fn chrome_top(&self) -> f32 {
        match () {
            // A titlebar along the foot leaves the panels' top edge to the window's (`shell.tsx:221`).
            _ if self.bottom => 0.0,
            _ if self.row_h > 0.0 && self.row_pad == 0.0 => self.row_h + TOP_INSET_UNDER_ROW,
            _ => self.row_h + TOP_INSET,
        }
    }

    /// Where the main area starts (`<main>`, `shell.tsx`): right under the titlebar row, above
    /// the inset the panels keep in it. A plugin's server cover fills it from there.
    pub fn main_top(&self) -> f32 {
        let bar = if self.bottom { 0.0 } else { self.row_h };
        bar + self.top_slot_h
    }

    /// Whether the sidebar opens with its own header line (traffic lights, the toggle's slot).
    /// Room the shell keeps along its foot for a titlebar there.
    pub fn foot(&self) -> f32 {
        if self.bottom { self.row_h } else { 0.0 }
    }

    pub fn sidebar_header(&self) -> bool {
        self.row_h == 0.0
    }

    pub(crate) fn sidebar_drag(&self) -> Option<fn(rune::El) -> rune::El> {
        self.sidebar_header().then_some(TitlebarDrag::titlebar_drag)
    }

    /// The room a header at the panel's top-left keeps for the collapsed sidebar toggle,
    /// counted from the shell inset plus the header's padding (18): past the traffic lights and
    /// their 10pt gap (`macTrafficLightsGap`), or just the toggle and its gap (32). None while
    /// the toggle stays in the titlebar row, or top tabs have no sidebar.
    pub fn collapsed_slot(&self) -> f32 {
        if !self.sidebar_header() {
            return 0.0;
        }
        if self.lights_end > 0.0 { self.lights_end + 10.0 - 18.0 + 32.0 } else { 32.0 }
    }

    /// What a header's `toggle-space` takes: the collapsed slot less the toggle's 4pt gap
    /// while the sidebar is closed.
    pub fn toggle_space(&self, sidebar_open: bool) -> f32 {
        let slot = self.collapsed_slot();
        if sidebar_open || slot == 0.0 { 0.0 } else { slot - 4.0 }
    }

    /// The header line's sidebar toggle's resting spot, top-left in window points, with the
    /// sidebar open `w` wide or closed.
    pub fn toggle_at(&self, open: bool, w: f32) -> (f32, f32) {
        let x = if open { w - super::INSET_END - 28.0 } else { 18.0 + self.collapsed_slot() - 4.0 - 28.0 };
        (x, 18.0)
    }
}

/// The caption buttons' symbols: white over a dark titlebar, black over a light one, as
/// Electron's `symbolColor` follows Desktop's tone. It's judged from the theme's own
/// background, so every theme reads in both modes: whichever of the two contrasts more
/// (relative luminance 0.179 is where they tie).
pub(crate) fn caption_color(bg: Color) -> Color {
    if bg.luminance() < 0.179 { Color::WHITE } else { Color::BLACK }
}

/// Attach the same window gesture to the shell and feature-owned header rows.
pub(super) trait TitlebarDrag {
    fn titlebar_drag(self) -> Self;
}

impl TitlebarDrag for rune::El {
    fn titlebar_drag(self) -> Self {
        #[cfg(target_os = "macos")]
        if manual_titlebar_drag() { return self.on_drag(drag_titlebar); }
        self.window_drag_thresholded()
    }
}

// On macOS 27.2 AppKit can end performWindowDragWithEvent: without
// starting a move (#76456). Keep the native path on earlier releases.
#[cfg(target_os = "macos")]
pub(super) fn manual_titlebar_drag() -> bool {
    static MANUAL: std::sync::LazyLock<bool> = std::sync::LazyLock::new(|| {
        let os = rune_objc::foundation::NSProcessInfo::process_info().operating_system_version();
        (os.majorVersion, os.minorVersion) >= (27, 2)
    });
    *MANUAL
}

#[cfg(target_os = "macos")]
pub(super) fn drag_titlebar(s: &mut crate::App, d: &mut rune::Drag, tx: &mut rune::Tx) {
    use rune::Phase;
    use rune_host::window::chrome;

    if d.cancelled { return; }
    match d.phase {
        // Rune cancels the paired on_press after four points on either axis.
        Phase::Down if d.clicks != 2 => { d.data = 4.0; return; }
        Phase::Move if d.clicks == 2 || d.dx.abs().max(d.dy.abs()) <= d.data => return,
        Phase::Up => return,
        Phase::Down | Phase::Move => {}
    }
    let Some(window) = crate::windows::handle(&s.window.id).and_then(|h| h.native_window()) else { return };
    if chrome::mac::style_mask_full_screen(&window) { return; }
    if d.phase == Phase::Down {
        chrome::titlebar_double_click(&window);
        return;
    }
    d.data = 0.0;
    let Some(win) = rune_host::platform::macos::ns_window(&window) else { return };
    // Travel is relative to the grab point in the moving window. Apply just
    // that difference to the live frame, in AppKit points with Y increasing up.
    let zoom = f64::from(tx.scale()) / win.backing_scale_factor();
    let mut frame = win.frame();
    frame.origin.x += f64::from(d.dx) * zoom;
    frame.origin.y -= f64::from(d.dy) * zoom;
    win.set_frame(frame, false);
}
