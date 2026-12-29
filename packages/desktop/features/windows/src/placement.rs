//! Where a window is, and where it opens again (Desktop's `window-state.ts`): one machine per
//! window, stepped on Rune's coalesced placement callback (`App::on_window_placement`, plus a
//! final sample at close and at quit), whose effect is the frame to save. The frame saved is
//! what restoring returns to (the window's own frame while restored, the system's record while
//! maximized, the frame from before full screen while full screen), how it was shown, and the
//! display it was on; `fit` turns it into where a launch opens it on the displays there are
//! then.

#![cfg(not(target_arch = "wasm32"))]
#![forbid(unsafe_code)]

use rune::Display;
use rune::WindowPlacement;
#[cfg(target_os = "linux")]
use rune::{NativeDisplayId, WindowGeometry};

use opencode_storage::WindowFrame as Frame;

/// Desktop's window size, in points, when none was saved.
const DEFAULT_SIZE: (f32, f32) = (1280.0, 800.0);
/// Desktop's Settings window size, in points, when none was saved (`windows/index.ts`, `opencode#67759`).
const SETTINGS_DEFAULT_SIZE: (f32, f32) = (980.0, 720.0);
/// Win32 places iconic (minimized) windows at `(-32000, -32000)` in physical desktop pixels.
const WIN32_ICONIC_COORD: i32 = -32000;

/// Returns `true` on Windows when both coordinates hit Win32's iconic (minimized) sentinel.
pub(super) const fn is_win32_iconic_position(x: i32, y: i32) -> bool {
    cfg!(windows) && x <= WIN32_ICONIC_COORD && y <= WIN32_ICONIC_COORD
}

/// A frame a window restores to: its top-left and its content size, in desktop pixels.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Normal {
    pub position: (i32, i32),
    pub size: (u32, u32),
}

/// How a window is shown, beside the frame it restores to.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Mode {
    #[default]
    Restored,
    Maximized,
    /// Full screen; leaving it returns to maximized or restored.
    FullScreen { maximized: bool },
}

/// Where a window is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Placement {
    /// Opened as `mode` at `normal` (what it was saved with; none for a new window), not read yet.
    Opening {
        mode: Mode,
        normal: Option<Normal>,
        /// Saved restored content size in desktop pixels, retained when `x`/`y` are absent (Wayland).
        #[cfg(target_os = "linux")]
        size: Option<(u32, u32)>,
        /// Display bounds paired with the saved restored size, for Wayland scale recovery on reopen.
        #[cfg(target_os = "linux")]
        display: Option<[i32; 4]>,
    },
    /// Read on a backend without global window positions (Wayland): shown as `mode`, restoring to
    /// `size` (desktop pixels) paired with `display`.
    #[cfg(target_os = "linux")]
    Sized { mode: Mode, size: (u32, u32), display: Option<[i32; 4]> },
    /// Read: shown as `mode` on `display`, restoring to `normal`.
    Placed { mode: Mode, normal: Normal, display: Option<[i32; 4]> },
}

impl Default for Placement {
    fn default() -> Self {
        Placement::Opening {
            mode: Mode::Restored,
            normal: None,
            #[cfg(target_os = "linux")]
            size: None,
            #[cfg(target_os = "linux")]
            display: None,
        }
    }
}

impl Placement {
    /// A window opening at `frame` (`fit`'s), or where the system puts a new one.
    pub fn opening(frame: Option<&Frame>) -> Placement {
        let Some(f) = frame else { return Placement::default() };
        let mode = match (f.full_screen, f.maximized) {
            (true, maximized) => Mode::FullScreen { maximized },
            (false, true) => Mode::Maximized,
            (false, false) => Mode::Restored,
        };
        let normal = f.x.zip(f.y).map(|position| Normal { position, size: (f.width, f.height) });
        Placement::Opening {
            mode,
            normal,
            #[cfg(target_os = "linux")]
            size: (f.width > 0 && f.height > 0).then_some((f.width, f.height)),
            #[cfg(target_os = "linux")]
            display: f.display,
        }
    }

    /// The window was read at `p`. A minimized window changes nothing: it opens again as it
    /// was shown before. Returns the frame to save, unless it's minimized.
    pub fn step(self, p: WindowPlacement) -> (Placement, Option<Frame>) {
        if p.minimized {
            return (self, None);
        }
        let (was, before, before_display) = match self {
            Placement::Opening { mode, normal, .. } => (mode, normal, None),
            #[cfg(target_os = "linux")]
            Placement::Sized { mode, display, .. } => (mode, None, display),
            Placement::Placed { mode, normal, display } => (mode, Some(normal), display),
        };
        let iconic_pos = is_win32_iconic_position(p.position.0, p.position.1);
        let current = (p.content_size.0 > 0 && p.content_size.1 > 0 && !iconic_pos)
            .then_some(Normal { position: p.position, size: p.content_size });
        let restore = p
            .restore
            .filter(|((x, y), (w, h))| *w > 0 && *h > 0 && !is_win32_iconic_position(*x, *y))
            .map(|(position, size)| Normal { position, size });
        // Win32 can transiently report a zero-extent client rect or iconic `(-32000, -32000)`
        // position without `minimized`: never clobber the saved restored frame with one, while
        // preserving a valid `restore` rect when provided.
        let (mode, normal) = match (p.full_screen, p.maximized) {
            // Full screen hides the frame it came from: keep the one from before it.
            (true, _) => {
                let Some(normal) = before.or(restore).or(current) else { return (self, None) };
                (Mode::FullScreen { maximized: was_maximized(was) }, normal)
            }
            // The system's record follows the window across displays; ours only as a fallback.
            (false, true) => {
                let Some(normal) = restore.or(before).or(current) else { return (self, None) };
                (Mode::Maximized, normal)
            }
            // Restored, or snapped: where it is on screen, as Desktop saves `getBounds()`.
            // When `position` hit Win32's iconic sentinel without `minimized`, keep a valid
            // `restore` rect (and prior mode) rather than dropping it.
            (false, false) => {
                if let Some(normal) = current {
                    (Mode::Restored, normal)
                } else if iconic_pos && let Some(normal) = restore {
                    (was, normal)
                } else {
                    return (self, None);
                }
            }
        };
        let p_display = p.display.map(|((x, y), (w, h))| [x, y, w as i32, h as i32]);
        let display = if iconic_pos { before_display.or(p_display) } else { p_display.or(before_display) };
        let next = Placement::Placed { mode, normal, display };
        (next, Some(next.frame()))
    }

    /// Updates window state from `App::on_window_geometry` on Wayland, where `App::on_placement`
    /// never fires because global coordinates are unavailable. Never overwrites a `Placed` state
    /// (X11/Windows/macOS), ignores unmapped samples before the window enters an output (such as
    /// the initial creation sample before `xdg_surface.configure` and `wl_surface.enter`), and
    /// preserves the last restored content size and paired display while maximized or full screen.
    #[cfg(target_os = "linux")]
    pub fn step_geometry(self, g: WindowGeometry, current_display: Option<[i32; 4]>) -> (Placement, Option<Frame>) {
        if !g.has_output {
            return (self, None);
        }
        let (was, before) = match self {
            Placement::Opening { mode, size, display, .. } => (mode, size.map(|s| (s, display))),
            Placement::Sized { mode, size, display } => (mode, Some((size, display))),
            Placement::Placed { .. } => return (self, None),
        };
        let current = (g.physical_size.0 > 0 && g.physical_size.1 > 0).then_some((g.physical_size, current_display));
        let (mode, (size, display)) = match (g.full_screen, g.maximized) {
            (true, _) => {
                let Some(restored) = before.or(current) else { return (self, None) };
                (Mode::FullScreen { maximized: was_maximized(was) }, restored)
            }
            (false, true) => {
                let Some(restored) = before.or(current) else { return (self, None) };
                (Mode::Maximized, restored)
            }
            (false, false) => {
                let Some(restored) = current else { return (self, None) };
                (Mode::Restored, restored)
            }
        };
        let next = Placement::Sized { mode, size, display };
        (next, Some(next.frame()))
    }

    fn frame(self) -> Frame {
        match self {
            Placement::Opening { .. } => Frame::default(),
            #[cfg(target_os = "linux")]
            Placement::Sized { mode, size, display } => Frame {
                x: None,
                y: None,
                width: size.0,
                height: size.1,
                maximized: was_maximized(mode),
                full_screen: matches!(mode, Mode::FullScreen { .. }),
                display,
            },
            Placement::Placed { mode, normal, display } => Frame {
                x: Some(normal.position.0),
                y: Some(normal.position.1),
                width: normal.size.0,
                height: normal.size.1,
                maximized: was_maximized(mode),
                full_screen: matches!(mode, Mode::FullScreen { .. }),
                display,
            },
        }
    }
}

fn was_maximized(mode: Mode) -> bool {
    matches!(mode, Mode::Maximized | Mode::FullScreen { maximized: true })
}

/// Whether the active Linux display server is Wayland, where `App::on_placement` never fires and
/// `xdg_toplevel` creation sizes are interpreted in logical points rather than physical pixels.
#[cfg(target_os = "linux")]
pub fn is_wayland_displays(displays: &[Display]) -> bool {
    if displays.iter().any(|d| matches!(d.native_id(), Some(NativeDisplayId::Wayland(_)))) {
        return true;
    }
    if displays
        .iter()
        .any(|d| matches!(d.native_id(), Some(NativeDisplayId::X11Crtc(_) | NativeDisplayId::X11Output(_))))
    {
        return false;
    }
    let backend = rune::env::var("RUNE_UNIX_BACKEND").or_else(|| rune::env::var("WINIT_UNIX_BACKEND"));
    match backend.as_deref().map(str::trim) {
        Some(v) if v.eq_ignore_ascii_case("x11") => false,
        Some(v) if v.eq_ignore_ascii_case("wayland") => true,
        _ => rune::env::var("WAYLAND_DISPLAY").is_some_and(|v| !v.is_empty()),
    }
}

/// Always `false` outside Linux.
#[cfg(not(target_os = "linux"))]
#[inline]
pub fn is_wayland_displays(_displays: &[Display]) -> bool {
    false
}

/// Denominator for encoding a Wayland window scale factor into a position-less `Frame.display`
/// sentinel (`lcm(120, 100) = 600` represents every `wp_fractional_scale_v1` `n/120` step and
/// every integer percentage without rounding error).
#[cfg(target_os = "linux")]
const WAYLAND_SCALE_DENOM: i32 = 600;
/// Negative `width`/`height` marker distinguishing an encoded Wayland scale
/// `[numerator, WAYLAND_SCALE_DENOM, -1, -1]` from real display bounds (strictly positive
/// `width`/`height`) and defaulted empty JSON `displayBounds: {}` (`0, 0`).
#[cfg(target_os = "linux")]
const WAYLAND_SCALE_TAG: i32 = -1;
/// Defensive bounds for a Wayland window scale factor when converting saved physical pixels
/// back to logical points.
#[cfg(target_os = "linux")]
const WAYLAND_SCALE_MIN: f64 = 0.25;
#[cfg(target_os = "linux")]
const WAYLAND_SCALE_MAX: f64 = 16.0;

#[cfg(target_os = "linux")]
fn normalize_wayland_scale(scale: f64) -> Option<f64> {
    (scale.is_finite() && scale > 0.0).then(|| scale.clamp(WAYLAND_SCALE_MIN, WAYLAND_SCALE_MAX))
}

/// Encodes a Wayland window scale factor into a position-less `Frame.display` sentinel without
/// altering the `WindowFrame` SQLite schema, boot packet, or JSON shape.
///
/// Preserves exact fractional scales (for example `1.25` from `wp_fractional_scale_v1`) even when
/// launch display metadata (`wl_output`) exposes only an integer scale (for example `2.0`), or
/// when a display's scale or presence changes between restarts.
#[cfg(target_os = "linux")]
pub(super) fn encode_wayland_scale(scale: f64) -> Option<[i32; 4]> {
    let clamped = normalize_wayland_scale(scale)?;
    let num = (clamped * f64::from(WAYLAND_SCALE_DENOM)).round();
    if !num.is_finite() || num < 1.0 || num > f64::from(i32::MAX) {
        return None;
    }
    Some([num as i32, WAYLAND_SCALE_DENOM, WAYLAND_SCALE_TAG, WAYLAND_SCALE_TAG])
}

/// Decodes the exact Wayland scale factor encoded by [`encode_wayland_scale`] on a position-less
/// frame (`x` and `y` both `None`).
#[cfg(target_os = "linux")]
fn wayland_frame_scale(f: &Frame) -> Option<f64> {
    if f.x.is_some() || f.y.is_some() {
        return None;
    }
    let d = f.display?;
    if d[2] != WAYLAND_SCALE_TAG || d[3] != WAYLAND_SCALE_TAG || d[1] != WAYLAND_SCALE_DENOM || d[0] <= 0 {
        return None;
    }
    let scale = f64::from(d[0]) / f64::from(d[1]);
    (scale.is_finite() && (WAYLAND_SCALE_MIN..=WAYLAND_SCALE_MAX).contains(&scale)).then_some(scale)
}

/// Converts a stored desktop-pixel frame size into logical points for Wayland window creation.
///
/// Rune's Wayland backend converts initial `WindowAttributes::inner_size` with `to_logical(1.0)`,
/// so passing `WindowOptions::physical_size` directly on HiDPI displays would multiply the window
/// size by its scale factor on every launch. Prefers an exact scale embedded in a position-less
/// Wayland frame over `fallback_scale`, validating and clamping non-finite or non-positive scales.
#[cfg(target_os = "linux")]
fn wayland_logical_size(f: &Frame, fallback_scale: f32) -> Option<(f32, f32)> {
    if f.width == 0 || f.height == 0 {
        return None;
    }
    let scale = wayland_frame_scale(f).or_else(|| normalize_wayland_scale(f64::from(fallback_scale))).unwrap_or(1.0);
    Some((
        (f64::from(f.width) / scale).round().max(1.0) as f32,
        (f64::from(f.height) / scale).round().max(1.0) as f32,
    ))
}

/// Seeds Wayland opening `scale` and `app_size` from `f`, keeping full `f64` scale precision
/// when converting the stored physical dimensions back to logical points.
#[cfg(target_os = "linux")]
pub fn apply_wayland_opening_size(f: &Frame, scale: &mut f32, app_size: &mut (f32, f32)) {
    if let Some(saved_scale) = wayland_frame_scale(f) {
        *scale = saved_scale as f32;
    }
    if let Some(size) = wayland_logical_size(f, *scale) {
        *app_size = size;
    }
}

/// Resolves the connected display `f` opens on, preferring an exact `f.display` bounds match over
/// center-point containment so mixed-DPI macOS displays whose per-screen physical rects overlap
/// (for example, a 2x primary beside a 1x secondary) keep their saved monitor.
pub fn target_display<'a>(f: &Frame, displays: &'a [Display]) -> Option<&'a Display> {
    let bounds = |d: &Display| [d.position.0, d.position.1, d.size.0 as i32, d.size.1 as i32];
    let center = f.x.zip(f.y).map(|(x, y)| {
        (x.saturating_add((f.width / 2) as i32), y.saturating_add((f.height / 2) as i32))
    });
    let contains_center = |d: &Display| {
        let Some((cx, cy)) = center else { return true };
        let b = bounds(d);
        cx >= b[0] && cy >= b[1] && cx < b[0].saturating_add(b[2]) && cy < b[1].saturating_add(b[3])
    };
    if let Some(saved) = f.display
        && let Some(matched) = displays.iter().find(|d| bounds(d) == saved)
        && (f.maximized || f.full_screen || contains_center(matched))
    {
        return Some(matched);
    }
    center.and_then(|_| displays.iter().find(|d| contains_center(d)))
}

/// Applies an opening `frame` to `spec`. On Wayland, leaves `position` and `physical_size` unset
/// so the logical `AppSpec::size` seeded by the caller is used directly. Elsewhere, passes the
/// matched display's explicit target for full-screen opens (and converts macOS physical origins to
/// logical points using that display's own scale so overlapping mixed-DPI rects do not drift to
/// the main screen).
pub fn apply_frame<A: 'static>(
    mut spec: rune::WindowSpec<A>,
    frame: Option<Frame>,
    displays: &[Display],
    wayland: bool,
) -> rune::WindowSpec<A> {
    if let Some(f) = frame {
        let target = (!wayland).then(|| target_display(&f, displays)).flatten();
        if !wayland {
            spec.options.physical_size = Some((f.width, f.height));
            if let Some((x, y)) = f.x.zip(f.y) {
                #[cfg(target_os = "macos")]
                let logical = target
                    .map(|d| d.scale)
                    .filter(|s| s.is_finite() && *s > 0.0)
                    .map(|s| (f64::from(x) / s, f64::from(y) / s));
                #[cfg(not(target_os = "macos"))]
                let logical: Option<(f64, f64)> = None;
                if let Some(pos) = logical {
                    spec = spec.logical_position(pos);
                } else {
                    spec.options.position = Some((x, y));
                }
            }
        }
        spec = spec.maximized(f.maximized);
        if f.full_screen
            && let Some(id) = target.and_then(|d| d.id.clone())
        {
            spec = spec.full_screen_on(rune::DisplayTarget::Id(id));
        } else {
            spec = spec.full_screen(f.full_screen);
        }
    }
    spec
}

/// Converts a window frame seeded from Electron (`BrowserWindow.getBounds()` logical DIPs) into
/// Rune's desktop-pixel coordinates using the matching display's scale factor (falling back to
/// the primary display).
pub fn from_logical(f: Frame, displays: &[Display]) -> Frame {
    let valid_scale = |d: &Display| if d.scale.is_finite() && d.scale > 0.0 { d.scale } else { 1.0 };
    let logical_size = |d: &Display| {
        let s = valid_scale(d);
        ((f64::from(d.size.0) / s).round() as i32, (f64::from(d.size.1) / s).round() as i32)
    };
    let logical_pos = |d: &Display| {
        let s = valid_scale(d);
        ((f64::from(d.position.0) / s).round() as i32, (f64::from(d.position.1) / s).round() as i32)
    };
    let by_display = f.display.and_then(|saved| {
        let same_size = |d: &&Display| logical_size(d) == (saved[2], saved[3]);
        displays
            .iter()
            .filter(same_size)
            .find(|d| {
                let (lx, ly) = logical_pos(d);
                (lx - saved[0]).abs() <= 2 && (ly - saved[1]).abs() <= 2
            })
            .or_else(|| displays.iter().filter(same_size).find(|d| d.primary))
            .or_else(|| displays.iter().find(same_size))
            .map(|d| (d, (saved[0], saved[1])))
    });
    let by_pos = by_display.or_else(|| {
        let (fx, fy) = (f.x?, f.y?);
        let (cx, cy) = (fx.saturating_add((f.width as i32) / 2), fy.saturating_add((f.height as i32) / 2));
        displays.iter().find_map(|d| {
            let (lx, ly) = logical_pos(d);
            let (lw, lh) = logical_size(d);
            (cx >= lx && cy >= ly && cx < lx + lw && cy < ly + lh).then_some((d, (lx, ly)))
        })
    });
    let Some((target, (ox, oy))) = by_pos.or_else(|| {
        displays.iter().find(|d| d.primary).or(displays.first()).map(|d| (d, logical_pos(d)))
    }) else {
        return f;
    };
    let scale = valid_scale(target);
    let mut width = (f64::from(f.width) * scale).round() as u32;
    let mut height = (f64::from(f.height) * scale).round() as u32;
    if f.x.is_none() || f.y.is_none() {
        width = width.min(target.size.0);
        height = height.min(target.size.1);
    }
    let x = f.x.map(|v| target.position.0.saturating_add(((f64::from(v) - f64::from(ox)) * scale).round() as i32));
    let y = f.y.map(|v| target.position.1.saturating_add(((f64::from(v) - f64::from(oy)) * scale).round() as i32));
    let display = f.display.map(|_| [target.position.0, target.position.1, target.size.0 as i32, target.size.1 as i32]);
    Frame { x, y, width, height, display, ..f }
}

/// Where a window saved at `f` opens on `displays` (Desktop's `resolveWindowState`):
/// - a frame without a place opens where the system puts it, at its size;
/// - a maximized or full screen window whose display is still there opens on it, even when its
///   restored frame was left on another display (it was moved there maximized), its frame
///   centred there and no larger than it;
/// - a frame that still fits on a display opens there;
/// - otherwise (its display is gone, or the layout changed), the default size centred on the
///   primary display, keeping maximized and full screen.
pub fn fit(f: Frame, displays: &[Display]) -> Option<Frame> {
    let (Some(fx), Some(fy)) = (f.x, f.y) else { return Some(f) };
    let bounds = |d: &Display| [d.position.0, d.position.1, d.size.0 as i32, d.size.1 as i32];
    let within = |b: [i32; 4], slack: i32| {
        fx >= b[0] - slack && fy >= b[1] - slack && fx + f.width as i32 <= b[0] + b[2] + slack && fy + f.height as i32 <= b[1] + b[3] + slack
    };
    let target = (f.maximized || f.full_screen).then(|| f.display.and_then(|saved| displays.iter().find(|d| bounds(d) == saved))).flatten();
    if let Some(target) = target.filter(|d| !within(bounds(d), 0)) {
        let [x, y, w, h] = bounds(target);
        let (width, height) = (f.width.min(w as u32), f.height.min(h as u32));
        return Some(Frame { x: Some(x + (w - width as i32) / 2), y: Some(y + (h - height as i32) / 2), width, height, ..f });
    }
    // A frame may hang a little off its display (the shadow's width, a window dragged to an edge).
    if displays.iter().any(|d| within(bounds(d), 16)) {
        return Some(f);
    }
    let primary = displays.iter().find(|d| d.primary).or(displays.first())?;
    let (w, h) = default_size(primary);
    let x = primary.position.0 + (primary.size.0 as i32 - w as i32).max(0) / 2;
    let y = primary.position.1 + (primary.size.1 as i32 - h as i32).max(0) / 2;
    Some(Frame { x: Some(x), y: Some(y), width: w, height: h, display: Some(bounds(primary)), ..f })
}

/// Where a window with nothing saved opens, as Desktop's first window does (a `BrowserWindow`
/// 1280 × 800 with no position): centred across the primary display, at its top on macOS (AppKit
/// keeps it under the menu bar), centred down it elsewhere.
pub fn first(displays: &[Display]) -> Option<Frame> {
    let primary = displays.iter().find(|d| d.primary).or(displays.first())?;
    let (w, h) = default_size(primary);
    let x = primary.position.0 + (primary.size.0 as i32 - w as i32).max(0) / 2;
    let y = if cfg!(target_os = "macos") { primary.position.1 } else { primary.position.1 + (primary.size.1 as i32 - h as i32).max(0) / 2 };
    let display = [primary.position.0, primary.position.1, primary.size.0 as i32, primary.size.1 as i32];
    Some(Frame { x: Some(x), y: Some(y), width: w, height: h, display: Some(display), ..Frame::default() })
}

/// Where a Settings window with nothing saved opens (980 x 720 points, centred on the primary
/// display, matching Desktop's `openSettings`, `opencode#67759`).
pub fn settings_default(displays: &[Display]) -> Option<Frame> {
    let primary = displays.iter().find(|d| d.primary).or(displays.first())?;
    let (w, h) = size_on(primary, SETTINGS_DEFAULT_SIZE);
    let x = primary.position.0 + (primary.size.0 as i32 - w as i32).max(0) / 2;
    let y = primary.position.1 + (primary.size.1 as i32 - h as i32).max(0) / 2;
    let display = [primary.position.0, primary.position.1, primary.size.0 as i32, primary.size.1 as i32];
    Some(Frame { x: Some(x), y: Some(y), width: w, height: h, display: Some(display), ..Frame::default() })
}

/// [`DEFAULT_SIZE`] in `d`'s pixels, no larger than `d`.
fn default_size(d: &Display) -> (u32, u32) {
    size_on(d, DEFAULT_SIZE)
}

fn size_on(d: &Display, points: (f32, f32)) -> (u32, u32) {
    let px = |v: f32| (f64::from(v) * d.scale) as u32;
    (px(points.0).min(d.size.0), px(points.1).min(d.size.1))
}

/// Delay after the last `App::on_placement` change before persisting the window frame.
const PLACEMENT_SETTLE_SECS: f64 = 0.5;
/// Sub-millisecond float tolerance when checking whether a keyed debounce deadline is due.
const PLACEMENT_DUE_EPS_SECS: f64 = 1e-4;
/// Replaceable, cancellable per-window wake key for debounced frame persistence (`"place_sv"`).
pub(super) const PLACEMENT_SAVE_WAKE_KEY: rune::WakeKey = rune::WakeKey::new(0x706c_6163_655f_7376);

/// Explicit debounce state machine for persisting settled frames delivered by `App::on_placement`.
///
/// Live moves and resizes slide one keyed wake (`PLACEMENT_SAVE_WAKE_KEY`) instead of flushing to
/// storage at drag frequency. Stationary windows remain in `Unsaved` or `Saved` with zero armed
/// wakes and zero synchronous OS `placement()` queries.
#[derive(Clone, Copy, Default, PartialEq)]
pub enum PlacementSave {
    #[default]
    Unsaved,
    Saved(Frame),
    Pending {
        saved: Option<Frame>,
        pending: Frame,
        due: f64,
    },
    /// Terminal state after `App::window_closed`: ignores later visibility, rest, or poll events
    /// so a post-close `on_visibility(false)` cannot write back a forgotten window's row.
    Closed,
}

#[derive(Clone, Copy)]
pub(super) enum PlacementSaveEvent {
    Observed { frame: Frame, now: f64 },
    Poll { now: f64 },
    Flush,
    RecordSaved(Frame),
    Close,
}

#[derive(Clone, Copy, PartialEq)]
pub(super) enum PlacementSaveEffect {
    None,
    WakeAt(f64),
    CancelWake,
    Save { frame: Frame, cancel_wake: bool },
}

impl PlacementSave {
    pub(super) fn latest(self) -> Option<Frame> {
        match self {
            Self::Unsaved | Self::Closed => None,
            Self::Saved(frame) => Some(frame),
            Self::Pending { pending, .. } => Some(pending),
        }
    }

    pub(super) fn pending(self) -> Option<Frame> {
        match self {
            Self::Pending { pending, .. } => Some(pending),
            Self::Unsaved | Self::Saved(_) | Self::Closed => None,
        }
    }

    pub(super) fn step(&mut self, event: PlacementSaveEvent) -> PlacementSaveEffect {
        match (*self, event) {
            (Self::Closed, _) => PlacementSaveEffect::None,
            (Self::Pending { .. }, PlacementSaveEvent::Close) => {
                *self = Self::Closed;
                PlacementSaveEffect::CancelWake
            }
            (_, PlacementSaveEvent::Close) => {
                *self = Self::Closed;
                PlacementSaveEffect::None
            }
            (cur, PlacementSaveEvent::Observed { frame, now }) => {
                let due = now
                    .is_finite()
                    .then(|| now.max(0.0) + PLACEMENT_SETTLE_SECS)
                    .filter(|d| d.is_finite());
                match cur {
                    Self::Unsaved => match due {
                        Some(due) => {
                            *self = Self::Pending { saved: None, pending: frame, due };
                            PlacementSaveEffect::WakeAt(due)
                        }
                        None => {
                            *self = Self::Saved(frame);
                            PlacementSaveEffect::Save { frame, cancel_wake: false }
                        }
                    },
                    Self::Saved(saved) if saved == frame => PlacementSaveEffect::None,
                    Self::Saved(saved) => match due {
                        Some(due) => {
                            *self = Self::Pending { saved: Some(saved), pending: frame, due };
                            PlacementSaveEffect::WakeAt(due)
                        }
                        None => {
                            *self = Self::Saved(frame);
                            PlacementSaveEffect::Save { frame, cancel_wake: false }
                        }
                    },
                    Self::Pending { saved, pending, .. } => {
                        if saved == Some(frame) {
                            *self = Self::Saved(frame);
                            PlacementSaveEffect::CancelWake
                        } else if pending == frame {
                            PlacementSaveEffect::None
                        } else if let Some(due) = due {
                            *self = Self::Pending { saved, pending: frame, due };
                            PlacementSaveEffect::WakeAt(due)
                        } else {
                            *self = Self::Saved(frame);
                            PlacementSaveEffect::Save { frame, cancel_wake: true }
                        }
                    }
                    Self::Closed => PlacementSaveEffect::None,
                }
            }
            (Self::Pending { pending, due, .. }, PlacementSaveEvent::Poll { now })
                if !now.is_finite() || now + PLACEMENT_DUE_EPS_SECS >= due =>
            {
                *self = Self::Saved(pending);
                PlacementSaveEffect::Save { frame: pending, cancel_wake: !now.is_finite() || now < due }
            }
            (_, PlacementSaveEvent::Poll { .. }) => PlacementSaveEffect::None,
            (Self::Pending { pending, .. }, PlacementSaveEvent::Flush) => {
                *self = Self::Saved(pending);
                PlacementSaveEffect::Save { frame: pending, cancel_wake: true }
            }
            (_, PlacementSaveEvent::Flush) => PlacementSaveEffect::None,
            (Self::Pending { .. }, PlacementSaveEvent::RecordSaved(frame)) => {
                *self = Self::Saved(frame);
                PlacementSaveEffect::CancelWake
            }
            (_, PlacementSaveEvent::RecordSaved(frame)) => {
                *self = Self::Saved(frame);
                PlacementSaveEffect::None
            }
        }
    }
}
