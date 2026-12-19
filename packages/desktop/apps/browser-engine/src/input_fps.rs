//! Off-screen frame rate pacing for browser tabs: matches each pane's window display refresh rate
//! (60..=240 Hz, seeded from the OS primary display and updated per-pane via `HostMsg::SetFrameRate`)
//! so windows on mixed-refresh displays (e.g. 120 Hz + 60 Hz) never clobber each other's OSR rate.
//!
//! While an agent's `Input.*` calls arrive, the tab runs at least at [`AGENT_INPUT_FPS`], and
//! returns to that tab's display-matched pane rate [`IDLE_AFTER`] after the last one.
//! State lives on the engine's main thread, where every `TypedCdpCall` and `poll_frames` runs.

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::sync::OnceLock;
use std::time::{Duration, Instant};

use cef::{BrowserHost, ImplBrowserHost};

pub const MIN_PANE_FPS: i32 = 60;
pub const MAX_PANE_FPS: i32 = 240;
/// Upper ceiling for software OSR visual production so high-refresh displays and agent input
/// bursts do not saturate CPU-only hosts while hardware shared-texture tabs keep up to 240 Hz.
pub const SOFTWARE_MAX_FPS: i32 = 60;
pub const AGENT_INPUT_FPS: i32 = 240;
const IDLE_AFTER: Duration = Duration::from_secs(1);

/// Lazy read-only OS display refresh rate fallback for panes without an explicit host rate.
static OS_DEFAULT_FPS: OnceLock<i32> = OnceLock::new();

thread_local! {
    /// Per-pane display-matched OSR frame rate keyed by `tab_id` (clamped to `MIN_PANE_FPS..=MAX_PANE_FPS`).
    static PANE_FPS: RefCell<HashMap<u64, i32>> = RefCell::new(HashMap::new());
    /// Fallback display rate for legacy hosts that send `HostMsg::SetFrameRate` without `tab_id`.
    static FALLBACK_FPS: Cell<Option<i32>> = const { Cell::new(None) };
    /// True once the engine is running in software OSR mode (caps visual production to `<= SOFTWARE_MAX_FPS`).
    static SOFTWARE_MODE: Cell<bool> = const { Cell::new(false) };
    static BOOSTED: RefCell<HashMap<u64, (Instant, BrowserHost)>> = RefCell::new(HashMap::new());
}

/// Switches OSR frame-rate capping between hardware (`60..=240` Hz) and software (`<= 60` Hz).
pub fn set_software_mode(enabled: bool) {
    SOFTWARE_MODE.with(|m| m.set(enabled));
}

pub fn is_software_mode() -> bool {
    SOFTWARE_MODE.with(Cell::get)
}

#[cfg(windows)]
#[allow(unsafe_code)]
fn query_default_fps() -> i32 {
    use windows::Win32::Graphics::Gdi::{DEVMODEW, ENUM_CURRENT_SETTINGS, EnumDisplaySettingsW};
    let mut mode = DEVMODEW {
        dmSize: std::mem::size_of::<DEVMODEW>() as u16,
        ..Default::default()
    };
    // SAFETY: plain Win32 query filling our owned `DEVMODEW` with its size initialized.
    let ok = unsafe { EnumDisplaySettingsW(windows::core::PCWSTR::null(), ENUM_CURRENT_SETTINGS, &mut mode) }.as_bool();
    if ok && mode.dmDisplayFrequency >= MIN_PANE_FPS as u32 {
        mode.dmDisplayFrequency.clamp(MIN_PANE_FPS as u32, MAX_PANE_FPS as u32) as i32
    } else {
        MIN_PANE_FPS
    }
}

#[cfg(not(windows))]
fn query_default_fps() -> i32 {
    MIN_PANE_FPS
}

fn effective_cap(fps: i32) -> i32 {
    let max = if is_software_mode() { SOFTWARE_MAX_FPS } else { MAX_PANE_FPS };
    fps.clamp(MIN_PANE_FPS, max)
}

fn clamp_fps(fps: u32) -> i32 {
    effective_cap(fps.clamp(MIN_PANE_FPS as u32, MAX_PANE_FPS as u32) as i32)
}

/// Default display-matched frame rate when a pane has not yet received a per-pane `SetFrameRate`.
pub fn default_fps() -> i32 {
    let raw = FALLBACK_FPS
        .with(|f| f.get())
        .unwrap_or_else(|| *OS_DEFAULT_FPS.get_or_init(query_default_fps));
    effective_cap(raw)
}

/// Target windowless frame rate for tab `tab_id` (its pane's display refresh rate, or [`default_fps`]).
pub fn pane_fps(tab_id: u64) -> i32 {
    let raw = PANE_FPS.with(|m| m.borrow().get(&tab_id).copied()).unwrap_or_else(default_fps);
    effective_cap(raw)
}

/// Whether `tab_id` has an explicit per-pane display refresh rate recorded.
pub fn has_pane_fps(tab_id: u64) -> bool {
    PANE_FPS.with(|m| m.borrow().contains_key(&tab_id))
}

/// Updates the display-matched frame rate for pane `tab_id`. Returns `Some(fps)` when its clamped
/// target changed.
pub fn set_pane_fps(tab_id: u64, fps: u32) -> Option<i32> {
    let clamped = clamp_fps(fps);
    let fallback = default_fps();
    PANE_FPS.with(|m| {
        let mut map = m.borrow_mut();
        let prev = map.insert(tab_id, clamped).unwrap_or(fallback);
        (prev != clamped).then_some(clamped)
    })
}

/// Updates the legacy process-wide fallback frame rate for hosts that omit `tab_id`.
pub fn set_default_fps(fps: u32) -> Option<i32> {
    let clamped = clamp_fps(fps);
    let prev = default_fps();
    FALLBACK_FPS.with(|f| f.set(Some(clamped)));
    (prev != clamped).then_some(clamped)
}

/// Whether tab `tab_id` is currently boosted for agent input.
pub fn is_boosted(tab_id: u64) -> bool {
    BOOSTED.with(|b| b.borrow().contains_key(&tab_id))
}

/// An agent's input call for tab `tab_id` arrived.
pub fn boost(tab_id: u64, host: &BrowserHost) {
    let base = pane_fps(tab_id);
    let target = if is_software_mode() { base } else { AGENT_INPUT_FPS.max(base) };
    BOOSTED.with(|b| {
        let mut b = b.borrow_mut();
        if !b.contains_key(&tab_id) {
            host.set_windowless_frame_rate(target);
        }
        b.insert(tab_id, (Instant::now() + IDLE_AFTER, host.clone()));
    });
}

/// Drops any pending input-FPS boost for a hidden tab while keeping its per-pane display rate so
/// waking restores the right monitor's FPS and `relax()` never overwrites a throttled hidden tab.
pub fn clear(tab_id: u64) {
    BOOSTED.with(|b| {
        b.borrow_mut().remove(&tab_id);
    });
}

/// Removes all FPS tracking (per-pane target and any pending boost) when a pane closes.
pub fn remove_pane(tab_id: u64) {
    PANE_FPS.with(|m| {
        m.borrow_mut().remove(&tab_id);
    });
    BOOSTED.with(|b| {
        b.borrow_mut().remove(&tab_id);
    });
}

/// Clears all per-pane FPS and boost entries on engine shutdown.
pub fn clear_all() {
    PANE_FPS.with(|m| m.borrow_mut().clear());
    BOOSTED.with(|b| b.borrow_mut().clear());
}

/// Returns each tab whose agent input stopped to its own pane's display-matched rate.
pub fn relax(now: Instant) {
    BOOSTED.with(|b| {
        b.borrow_mut().retain(|&tab_id, (until, host)| {
            if *until > now {
                return true;
            }
            host.set_windowless_frame_rate(pane_fps(tab_id));
            false
        });
    });
}
